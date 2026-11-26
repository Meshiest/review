//! `<config dir>/review/config.toml`: the forges, the inbox sections, the
//! repositories with sections of their own, and the workspaces "Review with
//! agent" runs in.
//!
//! Everything here blocks (disk, child processes); the app calls it from a
//! background task. On first run the file is written from the forge CLIs that
//! are logged in, with comments that explain each field. Each later start asks
//! the CLIs again and appends a forge for each host none of them had reported
//! before; `logins.txt` beside the file remembers the hosts seen, so a forge
//! taken out of the file stays out.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use forge::model::{ForgeKind, RepoRef};
use serde::Deserialize;

/// How long one CLI may take to say which hosts it is logged in to.
const DETECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The scp-style address git uses when a forge gives no other.
const DEFAULT_CLONE_URL: &str = "git@{host}:{owner}/{name}.git";

/// A built-in inbox section a forge contributes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    ReviewRequested,
    /// The user's own open pull requests that wait on them: a change
    /// request or unresolved threads. Picked out of the authored list, so it
    /// costs no query of its own.
    ChangesRequested,
    AuthoredByMe,
}

impl SectionKind {
    /// In inbox order.
    pub const ALL: [Self; 3] = [
        Self::ReviewRequested,
        Self::ChangesRequested,
        Self::AuthoredByMe,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::ReviewRequested => "Review requested",
            Self::ChangesRequested => "Changes requested",
            Self::AuthoredByMe => "Created by me",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::ReviewRequested => "review_requested",
            Self::ChangesRequested => "changes_requested",
            Self::AuthoredByMe => "authored_by_me",
        }
    }

    /// The forge query whose list feeds it.
    pub fn query(self) -> forge::model::InboxSection {
        match self {
            Self::ReviewRequested => forge::model::InboxSection::ReviewRequested,
            Self::ChangesRequested | Self::AuthoredByMe => forge::model::InboxSection::AuthoredByMe,
        }
    }

    /// Whether its header offers "Hide drafts".
    #[must_use]
    pub fn can_hide_drafts(self) -> bool {
        matches!(self, Self::ReviewRequested | Self::ChangesRequested)
    }

    /// Whether its header offers "Remove from inbox"; the others are taken
    /// out by editing `sections`.
    #[must_use]
    pub fn removable(self) -> bool {
        self == Self::ChangesRequested
    }

    /// The built-in section titled `title`.
    #[must_use]
    pub fn of_title(title: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.title() == title)
    }
}

fn default_sections() -> Vec<SectionKind> {
    SectionKind::ALL.to_vec()
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgeEntry {
    pub kind: ForgeKind,
    pub host: String,
    #[serde(default = "default_sections")]
    pub sections: Vec<SectionKind>,
    /// Built-in sections the user took out with "Remove from inbox", so a
    /// `sections` list that predates them does not gain them again.
    #[serde(default)]
    pub removed_sections: Vec<SectionKind>,
    /// A template with `{host}`, `{owner}` and `{name}`.
    pub clone_url: Option<String>,
}

impl ForgeEntry {
    /// A `sections` list written before "Changes requested" existed gains
    /// it when it feeds "Created by me", which it is picked out of, unless
    /// the user removed it.
    fn add_new_sections(&mut self) {
        let new = SectionKind::ChangesRequested;
        if self.sections.contains(&SectionKind::AuthoredByMe)
            && !self.sections.contains(&new)
            && !self.removed_sections.contains(&new)
        {
            self.sections.push(new);
            self.sections.sort();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoEntry {
    /// The forge's host, as in `[[forges]]`.
    pub host: String,
    /// `owner/name`; a GitLab owner may be a nested group.
    pub repo: String,
    /// A clone the user already has. Fetched into, never checked out.
    pub clone: Option<PathBuf>,
    /// The URL git fetches from, when the forge's `clone_url` does not fit.
    pub remote: Option<String>,
}

impl RepoEntry {
    /// The repository, or `None` when `repo` is not `owner/name`.
    pub fn repo_ref(&self) -> Option<RepoRef> {
        let (owner, name) = self.repo.trim_matches('/').rsplit_once('/')?;
        (!owner.is_empty() && !name.is_empty()).then(|| RepoRef::new(&self.host, owner, name))
    }
}

/// `[[workspaces]]`: where "Review with agent" runs: a machine, a directory
/// there and the agent, for the repositories it lists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "WorkspaceTable")]
pub struct WorkspaceEntry {
    /// What the menus and the settings call it; no two workspaces share
    /// one, ignoring case.
    pub name: String,
    /// The repositories it is used for: `owner/name` on any forge, or
    /// `host/owner/name` on one. Picking it for another repository adds
    /// that one.
    pub repos: Vec<String>,
    /// `local` for this PC, or a `Host` of the SSH config.
    pub machine: String,
    /// The repository's directory there: a clone the pull request's
    /// worktree is added off, or an empty or missing directory to clone into.
    pub path: String,
    /// The agent's working directory: the user's own project, whose agent
    /// config applies. Without it the agent starts in the worktree.
    pub workdir: Option<String>,
    /// The agent's command. Default `claude`.
    pub command: Option<String>,
    /// The first prompt, with placeholders; default: review the pull request.
    pub prompt: Option<String>,
    /// Lets the agent run commands and edit files, which gives it the
    /// user's full file and network access (a shell reads any file) while
    /// the pull request's text, which can ask it for anything, is in its
    /// context. Off by default.
    pub allow_commands: bool,
    /// An older config's `preferred = true`: the default for its
    /// repositories until the workspaces are next written, which moves it
    /// into the settings' per-repository defaults.
    pub preferred: bool,
}

/// `[[workspaces]]` as the file has it, with the keys older versions wrote:
/// `repo` (and `host`) for its one repository, and `preferred`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceTable {
    name: Option<String>,
    #[serde(default)]
    repos: Vec<String>,
    host: Option<String>,
    repo: Option<String>,
    #[serde(default = "local_machine")]
    machine: String,
    path: String,
    workdir: Option<String>,
    command: Option<String>,
    prompt: Option<String>,
    #[serde(default)]
    allow_commands: bool,
    #[serde(default)]
    preferred: bool,
}

impl TryFrom<WorkspaceTable> for WorkspaceEntry {
    type Error = String;

    /// An older table is named after its repository, which it lists.
    fn try_from(table: WorkspaceTable) -> Result<Self, String> {
        let old = table
            .repo
            .as_deref()
            .map(|repo| repo.trim().trim_matches('/'));
        let listed = match (table.host.as_deref(), old) {
            (Some(_), None) => {
                return Err("`host` goes with `repo`; list \"host/owner/name\" in `repos`".into());
            }
            (Some(host), Some(repo)) => Some(format!("{}/{repo}", host.trim())),
            (None, repo) => repo.map(str::to_owned),
        };
        let name = table
            .name
            .or_else(|| old.map(str::to_owned))
            .ok_or_else(|| "a workspace needs a `name`".to_owned())?;
        let mut repos = table.repos;
        if let Some(listed) = listed
            && !repos.iter().any(|repo| repo.eq_ignore_ascii_case(&listed))
        {
            repos.push(listed);
        }
        Ok(Self {
            name,
            repos,
            machine: table.machine,
            path: table.path,
            workdir: table.workdir,
            command: table.command,
            prompt: table.prompt,
            allow_commands: table.allow_commands,
            preferred: table.preferred,
        })
    }
}

fn local_machine() -> String {
    crate::machines::LOCAL_HOST.to_owned()
}

/// Whether `pattern`, a workspace's `owner/name` (on any forge) or
/// `host/owner/name`, names `repo`. Forges compare names ignoring case.
/// A pattern that reads as pinned ([`pinned_repo`]) names only its own
/// forge's repository, never one elsewhere whose group is spelled like the
/// host; one with a dotless first part, such as an intranet host, can be
/// read either way.
#[must_use]
pub fn repo_matches(pattern: &str, repo: &RepoRef) -> bool {
    let path = repo.path();
    if let Some(pinned) = pinned_repo(pattern) {
        return pinned.host.eq_ignore_ascii_case(&repo.host)
            && pinned.path().eq_ignore_ascii_case(&path);
    }
    let pattern = pattern.trim().trim_matches('/');
    pattern.eq_ignore_ascii_case(&path)
        || pattern.split_once('/').is_some_and(|(host, rest)| {
            host.eq_ignore_ascii_case(&repo.host) && rest.eq_ignore_ascii_case(&path)
        })
}

/// `repo` as a workspace lists it when it is picked for it, and as the
/// settings key its default workspace: `host/owner/name`.
#[must_use]
pub fn repo_pattern(repo: &RepoRef) -> String {
    format!("{}/{}", repo.host, repo.path())
}

/// The repository `pattern` names on one forge, when it reads as
/// `host/owner/name`: a first part with a dot or a port before an owner and
/// a name.
#[must_use]
pub fn pinned_repo(pattern: &str) -> Option<RepoRef> {
    let (host, path) = pattern.trim().trim_matches('/').split_once('/')?;
    let (owner, name) = path.rsplit_once('/')?;
    let named = !owner.is_empty() && !name.is_empty();
    (named && host.contains(['.', ':'])).then(|| RepoRef::new(host, owner, name))
}

impl WorkspaceEntry {
    /// Whether this workspace lists `repo`.
    #[must_use]
    pub fn is_for(&self, repo: &RepoRef) -> bool {
        self.repos.iter().any(|pattern| repo_matches(pattern, repo))
    }

    /// The agent's command, `claude` when none is set.
    #[must_use]
    pub fn command(&self) -> &str {
        self.command
            .as_deref()
            .filter(|command| !command.trim().is_empty())
            .unwrap_or(crate::machines::DEFAULT_COMMAND)
    }

    /// The working directory, when one is set.
    #[must_use]
    pub fn workdir(&self) -> Option<&str> {
        self.workdir.as_deref().filter(|dir| !dir.trim().is_empty())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the cache and app-owned bare repositories live.
    pub data_dir: Option<PathBuf>,
    #[serde(default)]
    pub forges: Vec<ForgeEntry>,
    #[serde(default)]
    pub repos: Vec<RepoEntry>,
    /// Extras for the machines of `~/.ssh/config` and this PC.
    #[serde(default)]
    pub machines: Vec<crate::machines::MachineEntry>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceEntry>,
}

/// A config file that exists but cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("no config directory on this platform")]
    NoConfigDir,
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{}: {source}", path.display())]
    Parse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("{}: {message}", path.display())]
    Edit { path: PathBuf, message: String },
}

impl Config {
    /// `<config dir>/review/config.toml`.
    pub fn default_path() -> Option<PathBuf> {
        dirs::config_dir().map(|dir| dir.join("review").join("config.toml"))
    }

    /// # Errors
    /// If the text is not valid config TOML.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        let mut config: Self = toml::from_str(text)?;
        config
            .forges
            .iter_mut()
            .for_each(ForgeEntry::add_new_sections);
        Ok(config)
    }

    /// Reads the file, or on first run detects the forges, writes the file
    /// and reads it back. Returns the config and whether it was created.
    ///
    /// # Errors
    /// If the file cannot be read, parsed or created.
    pub fn load_or_create(path: &Path) -> Result<(Self, bool), ConfigError> {
        let io_error = |source| ConfigError::Io {
            path: path.to_owned(),
            source,
        };
        let (text, created) = match std::fs::read_to_string(path) {
            Ok(text) => (text, false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let detected = detect_forges();
                let text = render(&detected);
                write_atomic(path, &text).map_err(io_error)?;
                let seen = detected.iter().map(|forge| forge.host.clone()).collect();
                // Without the record the next start compares with the file
                // alone, which is as good right after writing it.
                let _ = write_seen(&seen_path(path), &seen);
                (text, true)
            }
            Err(error) => return Err(io_error(error)),
        };
        let config = Self::parse(&text).map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source: Box::new(source),
        })?;
        Ok((config, created))
    }

    /// The configured data dir, or the platform's local data dir.
    pub fn data_dir(&self) -> PathBuf {
        self.data_dir.clone().unwrap_or_else(|| {
            dirs::data_local_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("review")
        })
    }

    pub fn forge(&self, host: &str) -> Option<&ForgeEntry> {
        self.forges.iter().find(|forge| forge.host == host)
    }

    pub fn repo(&self, repo: &RepoRef) -> Option<&RepoEntry> {
        self.repos
            .iter()
            .find(|entry| entry.repo_ref().as_ref() == Some(repo))
    }

    /// The URL git fetches `repo` from.
    pub fn remote_url(&self, repo: &RepoRef) -> String {
        if let Some(remote) = self.repo(repo).and_then(|entry| entry.remote.clone()) {
            return remote;
        }
        let template = self
            .forge(&repo.host)
            .and_then(|forge| forge.clone_url.as_deref())
            .unwrap_or(DEFAULT_CLONE_URL);
        template
            .replace("{host}", &repo.host)
            .replace("{owner}", &repo.owner)
            .replace("{name}", &repo.name)
    }
}

fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// A TOML basic string.
fn quote(text: &str) -> String {
    toml::Value::String(text.to_owned()).to_string()
}

/// The first-run file: the detected forges, then commented examples.
pub fn render(forges: &[ForgeEntry]) -> String {
    let mut out = String::from(
        "# review configuration, read at startup.\n\
         # Written on first run from the forge CLIs that were logged in (gh, glab, fj);\n\
         # a host one of them logs in to later is appended at startup.\n\
         # Tokens are never stored here; the app asks the CLIs for them.\n\
         \n\
         # Where the cache and app-owned bare repositories live. Default: the\n\
         # platform's local data dir, under `review`.\n\
         # data_dir = \"D:/review-data\"\n\
         \n\
         # One [[forges]] per forge account.\n\
         #   kind       github, gitlab or forgejo\n\
         #   host       the web host\n\
         #   sections   inbox sections it feeds: \"review_requested\" (on GitHub also the\n\
         #              open ones you reviewed without approving), \"changes_requested\"\n\
         #              (your pull requests with a change request or unresolved threads),\n\
         #              \"authored_by_me\"\n\
         #   removed_sections  built-in sections taken out with \"Remove from inbox\";\n\
         #              list one in `sections` again to bring it back\n\
         #   clone_url  how git reaches its repositories; {host}, {owner}, {name} are filled in\n",
    );
    if forges.is_empty() {
        out.push_str(
            "# No logged-in CLI was found. Log in with `gh auth login`, `glab auth login`\n\
             # or `fj auth login` and start review again (new logins are added here at\n\
             # startup), or add one:\n\
             # [[forges]]\n\
             # kind = \"github\"\n\
             # host = \"github.com\"\n",
        );
    }
    for forge in forges {
        render_forge(&mut out, forge);
    }
    out.push_str(
        "\n# One [[repos]] per repository that gets its own inbox section, listing its\n\
         # open pull requests.\n\
         #   host    the forge's host, as above\n\
         #   repo    owner/name\n\
         #   clone   optional: a clone you already have; review fetches into it and\n\
         #           never checks out, resets or moves HEAD. Without it, review keeps a\n\
         #           bare repository under data_dir.\n\
         #   remote  optional: the URL git fetches from, when clone_url does not fit\n\
         # [[repos]]\n\
         # host = \"github.com\"\n\
         # repo = \"owner/name\"\n\
         # clone = \"C:/src/name\"\n\
         \n\
         # Terminals and worktrees run on this PC or on a Host of ~/.ssh/config\n\
         # (connected only when you pick it). One [[machines]] per host adds:\n\
         #   host        the Host name, or \"local\" for this PC\n\
         #   repos_root  where clones live there: owner/name is at <repos_root>/<name>;\n\
         #               without one, review keeps a clone under ~/.cache/review there\n\
         #   clones      a clone per repository (\"owner/name\" = path), before repos_root\n\
         #   command     what \"Open on machine\" runs in the worktree (default claude)\n\
         #   shell       the shell a terminal there starts\n\
         # [[machines]]\n\
         # host = \"devbox\"\n\
         # repos_root = \"~/dev\"\n\
         \n\
         # \"Review with agent\" runs the agent in a terminal, in the pull request's\n\
         # worktree. Each [[workspaces]] says where; the Workspaces section of the\n\
         # settings page edits them.\n\
         #   name      what the menus call it, such as \"fandom\"; one per workspace\n\
         #   repos     the repositories it is used for: \"owner/name\" on any forge, or\n\
         #             \"host/owner/name\" on one. Picking the workspace for another\n\
         #             repository in Review with agent's menu adds that one, and the\n\
         #             one picked last is that repository's default (kept in\n\
         #             settings.toml). A workspace with none is offered for every\n\
         #             repository.\n\
         #   machine   \"local\" for this PC, or a Host of ~/.ssh/config\n\
         #   path      the repository's directory there: a clone (the worktree goes in\n\
         #             its .claude/worktrees/pr-N), or an empty or missing directory\n\
         #             it is cloned into first\n\
         #   workdir   optional: your own project, where the agent starts so its\n\
         #             .mcp.json, .claude/ settings, skills and CLAUDE.md apply; the\n\
         #             worktree is added with --add-dir. Must not contain path.\n\
         #   command   the agent (default claude); another agent asks before it runs\n\
         #   prompt    the first prompt; {number}, {owner}, {name}, {repo}, {host},\n\
         #             {url}, {context} (the file with the pull request's text) and\n\
         #             {worktree} are filled in; {{ and }} are braces\n\
         #   allow_commands  true lets the agent run commands and edit files: that\n\
         #             gives it your full file and network access while the pull\n\
         #             request's text is in its context. Off by default.\n\
         # An older table's repo = \"owner/name\" (with host) still loads, named after\n\
         # the repository; a save writes name and repos in its place.\n\
         # [[workspaces]]\n\
         # name = \"name\"\n\
         # repos = [\"owner/name\"]\n\
         # machine = \"local\"\n\
         # path = \"C:/src/name\"\n\
         # prompt = \"/code-review {url}\"\n",
    );
    out
}

/// Replaces the `[[workspaces]]` tables of the config at `path` with
/// `workspaces`, leaving the rest of the file (comments, order, the other
/// tables) as it was. A table that stays keeps its own comments; one added
/// goes at the end. A missing file is created with just these tables.
///
/// # Errors
/// If the file cannot be read, does not parse, or cannot be written.
pub fn save_workspaces(path: &Path, workspaces: &[WorkspaceEntry]) -> Result<(), ConfigError> {
    let io_error = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(io_error(error)),
    };
    let text = with_workspaces(&text, workspaces).map_err(|error| ConfigError::Edit {
        path: path.to_owned(),
        message: error,
    })?;
    write_atomic(path, &text).map_err(io_error)
}

/// `text` with its `[[workspaces]]` tables replaced by `workspaces`.
fn with_workspaces(text: &str, workspaces: &[WorkspaceEntry]) -> Result<String, String> {
    use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    if !doc.contains_key("workspaces") {
        doc.insert("workspaces", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let tables = doc["workspaces"]
        .as_array_of_tables_mut()
        .ok_or_else(|| "`workspaces` is not a list of [[workspaces]] tables".to_owned())?;
    while tables.len() > workspaces.len() {
        tables.remove(tables.len() - 1);
    }
    for (ix, entry) in workspaces.iter().enumerate() {
        if ix == tables.len() {
            tables.push(Table::new());
        }
        let table = tables.get_mut(ix).expect("pushed above");
        // An older table's first key, `repo` or `host`, gives way to `name`,
        // which keeps the comments above it.
        let older = !table.contains_key("name");
        let first = table
            .iter()
            .next()
            .map(|(key, _)| key.to_owned())
            .filter(|key| older && LEGACY_WORKSPACE_KEYS.contains(&key.as_str()))
            .and_then(|key| table.key(&key).map(|key| key.leaf_decor().clone()));
        for key in LEGACY_WORKSPACE_KEYS {
            table.remove(key);
        }
        let fields = [
            ("name", Some(entry.name.as_str())),
            ("machine", Some(entry.machine.as_str())),
            ("path", Some(entry.path.as_str())),
            ("workdir", entry.workdir.as_deref()),
            ("command", entry.command.as_deref()),
            ("prompt", entry.prompt.as_deref()),
        ];
        for (name, field) in fields {
            match field.filter(|text| !text.trim().is_empty()) {
                // Unchanged values keep their formatting and comments.
                Some(text) if table.get(name).and_then(Item::as_str) == Some(text) => {}
                Some(text) => {
                    table.insert(name, value(text));
                }
                None => {
                    table.remove(name);
                }
            }
        }
        let repos: Vec<&str> = entry.repos.iter().map(|repo| repo.trim()).collect();
        let same = table
            .get("repos")
            .and_then(Item::as_array)
            .is_some_and(|had| {
                had.iter()
                    .map(toml_edit::Value::as_str)
                    .eq(repos.iter().copied().map(Some))
            });
        if repos.is_empty() {
            table.remove("repos");
        } else if !same {
            table.insert(
                "repos",
                value(repos.into_iter().collect::<toml_edit::Array>()),
            );
        }
        for (name, on) in [
            ("allow_commands", entry.allow_commands),
            ("preferred", entry.preferred),
        ] {
            match on {
                true if table.get(name).and_then(Item::as_bool) == Some(true) => {}
                true => {
                    table.insert(name, value(true));
                }
                false => {
                    table.remove(name);
                }
            }
        }
        if older {
            let rank = |key: &str| {
                WORKSPACE_KEYS
                    .iter()
                    .position(|known| *known == key)
                    .unwrap_or(WORKSPACE_KEYS.len())
            };
            table.sort_values_by(|a, _, b, _| rank(a).cmp(&rank(b)));
            if let (Some(decor), Some(mut name)) = (first, table.key_mut("name")) {
                *name.leaf_decor_mut() = decor;
            }
        }
    }
    if tables.is_empty() {
        doc.remove("workspaces");
    }
    Ok(doc.to_string())
}

/// A `[[workspaces]]` table's keys in the order a save writes them.
const WORKSPACE_KEYS: [&str; 9] = [
    "name",
    "repos",
    "machine",
    "path",
    "workdir",
    "command",
    "prompt",
    "allow_commands",
    "preferred",
];

/// The keys only older `[[workspaces]]` tables have; a save writes `name`
/// and `repos` instead.
const LEGACY_WORKSPACE_KEYS: [&str; 2] = ["host", "repo"];

/// Removes the `[[repos]]` tables for `repo` from the config at `path`,
/// leaving the rest of the file (comments, order, the other tables) as it
/// was. A missing file or a repository that is not listed changes nothing.
///
/// # Errors
/// If the file cannot be read, does not parse, or cannot be written.
pub fn remove_repo(path: &Path, repo: &RepoRef) -> Result<(), ConfigError> {
    let io_error = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error(error)),
    };
    let edited = without_repo(&text, repo).map_err(|message| ConfigError::Edit {
        path: path.to_owned(),
        message,
    })?;
    if edited == text {
        return Ok(());
    }
    write_atomic(path, &edited).map_err(io_error)
}

/// `text` without the `[[repos]]` tables for `repo`, matched by host and
/// `owner/name` as [`Config::repo`] does.
fn without_repo(text: &str, repo: &RepoRef) -> Result<String, String> {
    use toml_edit::{DocumentMut, Item, Table};

    let is_repo = |table: &Table| {
        let field = |name: &str| table.get(name).and_then(Item::as_str).map(str::to_owned);
        let (Some(host), Some(name)) = (field("host"), field("repo")) else {
            return false;
        };
        let entry = RepoEntry {
            host,
            repo: name,
            clone: None,
            remote: None,
        };
        entry.repo_ref().as_ref() == Some(repo)
    };

    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let Some(item) = doc.get_mut("repos") else {
        return Ok(text.to_owned());
    };
    let tables = item
        .as_array_of_tables_mut()
        .ok_or_else(|| "`repos` is not a list of [[repos]] tables".to_owned())?;
    let matching: Vec<usize> = tables
        .iter()
        .enumerate()
        .filter(|(_, table)| is_repo(table))
        .map(|(ix, _)| ix)
        .collect();
    if matching.is_empty() {
        return Ok(text.to_owned());
    }
    for ix in matching.into_iter().rev() {
        tables.remove(ix);
    }
    if tables.is_empty() {
        doc.remove("repos");
    }
    Ok(doc.to_string())
}

/// Takes the built-in section `kind` out of every forge that feeds it in the
/// config at `path`: out of `sections` (written out in full where it was
/// left to the default) and into `removed_sections`. The rest of the file
/// stays as it was; a missing file changes nothing.
///
/// # Errors
/// If the file cannot be read, does not parse, or cannot be written.
pub fn remove_section(path: &Path, kind: SectionKind) -> Result<(), ConfigError> {
    let io_error = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error(error)),
    };
    let edited = without_section(&text, kind).map_err(|message| ConfigError::Edit {
        path: path.to_owned(),
        message,
    })?;
    if edited == text {
        return Ok(());
    }
    write_atomic(path, &edited).map_err(io_error)
}

fn without_section(text: &str, kind: SectionKind) -> Result<String, String> {
    use toml_edit::{Array, DocumentMut, value};

    fn keys(kinds: impl Iterator<Item = SectionKind>) -> Array {
        kinds.map(SectionKind::key).collect()
    }

    let config = Config::parse(text).map_err(|e| e.to_string())?;
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let Some(tables) = doc
        .get_mut("forges")
        .and_then(|item| item.as_array_of_tables_mut())
    else {
        return Ok(text.to_owned());
    };
    let mut changed = false;
    for (table, forge) in tables.iter_mut().zip(&config.forges) {
        if !forge.sections.contains(&kind) {
            continue;
        }
        let kept = forge.sections.iter().copied().filter(|&s| s != kind);
        table["sections"] = value(keys(kept));
        let removed = forge
            .removed_sections
            .iter()
            .copied()
            .filter(|&s| s != kind);
        table["removed_sections"] = value(keys(removed.chain([kind])));
        changed = true;
    }
    Ok(if changed {
        doc.to_string()
    } else {
        text.to_owned()
    })
}

/// One `[[forges]]` table, after a blank line.
fn render_forge(out: &mut String, forge: &ForgeEntry) {
    let sections: Vec<String> = forge.sections.iter().map(|s| quote(s.key())).collect();
    let _ = write!(
        out,
        "\n[[forges]]\nkind = {}\nhost = {}\nsections = [{}]\n",
        quote(forge.kind.as_str()),
        quote(&forge.host),
        sections.join(", ")
    );
    if !forge.removed_sections.is_empty() {
        let removed: Vec<String> = forge
            .removed_sections
            .iter()
            .map(|s| quote(s.key()))
            .collect();
        let _ = writeln!(out, "removed_sections = [{}]", removed.join(", "));
    }
    if let Some(url) = &forge.clone_url {
        let _ = writeln!(out, "clone_url = {}", quote(url));
    }
}

/// `logins.txt` beside the config file: one host per line that a CLI has
/// reported logged in.
#[must_use]
pub fn seen_path(config: &Path) -> PathBuf {
    config.with_file_name("logins.txt")
}

fn read_seen(path: &Path) -> io::Result<Option<BTreeSet<String>>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(
            text.lines()
                .map(str::trim)
                .filter(|line| is_host(line))
                .map(str::to_owned)
                .collect(),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_seen(path: &Path, seen: &BTreeSet<String>) -> io::Result<()> {
    let text: String = seen.iter().map(|host| format!("{host}\n")).collect();
    write_atomic(path, &text)
}

/// The detected forges to add: hosts the config does not list and no CLI
/// reported before. With no record of what was seen (a config from before
/// the record), everything the config lacks is new.
#[must_use]
pub fn new_logins(
    config: &Config,
    detected: &[ForgeEntry],
    seen: Option<&BTreeSet<String>>,
) -> Vec<ForgeEntry> {
    detected
        .iter()
        .filter(|forge| config.forge(&forge.host).is_none())
        .filter(|forge| seen.is_none_or(|seen| !seen.contains(&forge.host)))
        .cloned()
        .collect()
}

/// Asks the CLIs which hosts they are logged in to, appends a `[[forges]]`
/// for each new one to the config at `path` (the rest of the file as it
/// was), and records every host seen. Returns the forges added.
///
/// # Errors
/// If the file or the record cannot be read or written, or the file does not
/// parse; nothing is added then.
pub fn add_new_logins(path: &Path) -> Result<Vec<ForgeEntry>, ConfigError> {
    add_logins(path, &detect_forges())
}

fn add_logins(path: &Path, detected: &[ForgeEntry]) -> Result<Vec<ForgeEntry>, ConfigError> {
    let io_error = |path: &Path| {
        let path = path.to_owned();
        move |source| ConfigError::Io { path, source }
    };
    let text = std::fs::read_to_string(path).map_err(io_error(path))?;
    let config = Config::parse(&text).map_err(|source| ConfigError::Parse {
        path: path.to_owned(),
        source: Box::new(source),
    })?;
    let seen_file = seen_path(path);
    let seen = read_seen(&seen_file).map_err(io_error(&seen_file))?;
    let added = new_logins(&config, detected, seen.as_ref());
    if !added.is_empty() {
        let mut text = text;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("\n# Added at startup from a new CLI login.");
        for forge in &added {
            render_forge(&mut text, forge);
        }
        write_atomic(path, &text).map_err(io_error(path))?;
    }
    let mut all = seen.unwrap_or_default();
    all.extend(config.forges.iter().map(|forge| forge.host.clone()));
    all.extend(detected.iter().map(|forge| forge.host.clone()));
    write_seen(&seen_file, &all).map_err(io_error(&seen_file))?;
    Ok(added)
}

/// The forges whose CLIs are logged in, each with the default sections. The
/// three CLIs are asked at once; one that is missing or slow is skipped.
pub fn detect_forges() -> Vec<ForgeEntry> {
    let probes: [(ForgeKind, &str, &[&str]); 3] = [
        (ForgeKind::GitHub, "gh", &["auth", "status"]),
        (ForgeKind::GitLab, "glab", &["auth", "status"]),
        (ForgeKind::Forgejo, "fj", &["auth", "list"]),
    ];
    let handles: Vec<_> = probes
        .into_iter()
        .map(|(kind, program, args)| {
            thread::spawn(move || (kind, run_cli(program, args).unwrap_or_default()))
        })
        .collect();
    let ports = forgejo_ssh_ports();
    let mut forges = Vec::new();
    for handle in handles {
        let Ok((kind, output)) = handle.join() else {
            continue;
        };
        let hosts = match kind {
            ForgeKind::Forgejo => output
                .lines()
                .map(str::trim)
                .filter(|line| is_host(line))
                .map(str::to_owned)
                .collect(),
            ForgeKind::GitHub | ForgeKind::GitLab => logged_in_hosts(&output),
        };
        for host in hosts {
            let clone_url = ports
                .get(&host)
                .map(|port| format!("ssh://git@{{host}}:{port}/{{owner}}/{{name}}.git"));
            forges.push(ForgeEntry {
                kind,
                host,
                sections: default_sections(),
                removed_sections: Vec::new(),
                clone_url,
            });
        }
    }
    forges
}

/// Hosts from `gh auth status` or `glab auth status`: "Logged in to <host> ...".
fn logged_in_hosts(output: &str) -> Vec<String> {
    let mut hosts: Vec<String> = output
        .lines()
        .filter_map(|line| line.split_once("Logged in to ").map(|(_, rest)| rest))
        .filter_map(|rest| rest.split_whitespace().next())
        .filter(|host| is_host(host))
        .map(str::to_owned)
        .collect();
    hosts.dedup();
    hosts
}

fn is_host(text: &str) -> bool {
    !text.is_empty()
        && text.contains('.')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
}

/// SSH ports fj knows from its `host:port` aliases, by host. Reads only the
/// alias table of `keys.json`, never the logins.
fn forgejo_ssh_ports() -> BTreeMap<String, u16> {
    #[derive(Deserialize)]
    struct Keys {
        #[serde(default)]
        aliases: BTreeMap<String, String>,
    }
    let Some(data) = dirs::data_dir() else {
        return BTreeMap::new();
    };
    let paths = if cfg!(windows) {
        ["forgejo-cli", "Cyborus"].map(|org| {
            data.join(org)
                .join("forgejo-cli")
                .join("data")
                .join("keys.json")
        })
    } else {
        [
            data.join("forgejo-cli").join("keys.json"),
            data.join("Cyborus").join("keys.json"),
        ]
    };
    paths
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .filter_map(|text| serde_json::from_str::<Keys>(&text).ok())
        .flat_map(|keys| keys.aliases)
        .filter_map(|(alias, host)| {
            let (alias_host, port) = alias.rsplit_once(':')?;
            (alias_host == host).then_some((host, port.parse().ok()?))
        })
        .collect()
}

/// stdout and stderr of a CLI (gh prints its status on stderr), or `None`
/// when it is missing or takes longer than [`DETECT_TIMEOUT`].
fn run_cli(program: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    no_console_window(&mut command);
    let child = command.spawn().ok()?;
    let id = child.id();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(DETECT_TIMEOUT) {
        Ok(Ok(output)) => {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push('\n');
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            Some(text)
        }
        Ok(Err(_)) => None,
        Err(_) => {
            kill(id);
            None
        }
    }
}

fn kill(pid: u32) {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("taskkill");
        command.args(["/F", "/T", "/PID", &pid.to_string()]);
        command
    } else {
        let mut command = Command::new("kill");
        command.args(["-9", &pid.to_string()]);
        command
    };
    no_console_window(&mut command);
    let _ = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Without it every CLI call flashes a console window.
fn no_console_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = command;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github() -> ForgeEntry {
        ForgeEntry {
            kind: ForgeKind::GitHub,
            host: "github.com".into(),
            sections: default_sections(),
            removed_sections: Vec::new(),
            clone_url: None,
        }
    }

    fn gitlab() -> ForgeEntry {
        ForgeEntry {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".into(),
            sections: default_sections(),
            removed_sections: Vec::new(),
            clone_url: None,
        }
    }

    /// A fresh directory under the workspace's git-ignored `.scratch`.
    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch")
            .join(format!("config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn new_logins_skip_listed_and_already_seen_hosts() {
        let config = Config::parse(&render(&[github()])).unwrap();
        let detected = [github(), gitlab()];
        let hosts = |forges: Vec<ForgeEntry>| -> Vec<String> {
            forges.into_iter().map(|forge| forge.host).collect()
        };
        assert_eq!(
            hosts(new_logins(&config, &detected, None)),
            ["gitlab.com"],
            "without a record, what the file lacks is new"
        );
        let seen = BTreeSet::from(["gitlab.com".to_owned()]);
        assert!(
            new_logins(&config, &detected, Some(&seen)).is_empty(),
            "a host seen before was taken out on purpose"
        );
    }

    #[test]
    fn a_new_login_is_appended_and_the_rest_of_the_file_kept() {
        let dir = scratch("append");
        let path = dir.join("config.toml");
        let mine = format!("{}\n# my own note\n", render(&[github()]));
        std::fs::write(&path, &mine).unwrap();

        let added = add_logins(&path, &[github(), gitlab()]).unwrap();
        assert_eq!(added, [gitlab()]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(&mine), "the file as it was comes first");
        let config = Config::parse(&text).unwrap();
        assert!(config.forge("gitlab.com").is_some());

        // Taken out by hand, it stays out on the next start.
        std::fs::write(&path, &mine).unwrap();
        assert!(add_logins(&path, &[github(), gitlab()]).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), mine);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rendered_file_parses_back() {
        let forgejo = ForgeEntry {
            kind: ForgeKind::Forgejo,
            host: "git.example.org".into(),
            sections: vec![SectionKind::ReviewRequested],
            removed_sections: Vec::new(),
            clone_url: Some("ssh://git@{host}:2222/{owner}/{name}.git".into()),
        };
        let text = render(&[github(), forgejo.clone()]);
        let config = Config::parse(&text).expect("rendered config parses");
        assert_eq!(config.forges, [github(), forgejo]);
        assert!(config.repos.is_empty());
        assert!(text.contains("# [[repos]]"), "examples stay commented");
        assert!(Config::parse(&render(&[])).unwrap().forges.is_empty());
    }

    #[test]
    fn an_old_config_gains_changes_requested() {
        let text = r#"
            [[forges]]
            kind = "github"
            host = "github.com"
            sections = ["review_requested", "authored_by_me"]

            [[forges]]
            kind = "forgejo"
            host = "git.example.org"
            sections = ["review_requested"]
        "#;
        let config = Config::parse(text).unwrap();
        assert_eq!(
            config.forges[0].sections,
            SectionKind::ALL,
            "in inbox order"
        );
        assert_eq!(
            config.forges[1].sections,
            [SectionKind::ReviewRequested],
            "only a forge that feeds Created by me"
        );
    }

    #[test]
    fn a_removed_section_stays_out() {
        let text = "[[forges]]
kind = \"github\"
host = \"github.com\"
                    # mine

[[forges]]
kind = \"gitlab\"
host = \"gitlab.com\"
                    sections = [\"review_requested\", \"authored_by_me\"]

                    [[forges]]
kind = \"forgejo\"
host = \"git.example.org\"
                    sections = [\"review_requested\"]
";
        let edited = without_section(text, SectionKind::ChangesRequested).unwrap();
        assert!(edited.contains("# mine"), "the rest of the file stays");
        let config = Config::parse(&edited).unwrap();
        let without = [SectionKind::ReviewRequested, SectionKind::AuthoredByMe];
        for forge in &config.forges[..2] {
            assert_eq!(forge.sections, without, "{}", forge.host);
            assert_eq!(forge.removed_sections, [SectionKind::ChangesRequested]);
        }
        assert_eq!(
            config.forges[2],
            Config::parse(text).unwrap().forges[2],
            "a forge without it is untouched"
        );
        assert_eq!(
            without_section(&edited, SectionKind::ChangesRequested).unwrap(),
            edited,
            "removing it again changes nothing"
        );

        // Listed again by hand, it is back.
        let back = edited.replacen(
            "sections = [\"review_requested\", \"authored_by_me\"]",
            "sections = [\"review_requested\", \"changes_requested\", \"authored_by_me\"]",
            1,
        );
        assert_eq!(
            Config::parse(&back).unwrap().forges[0].sections,
            SectionKind::ALL
        );

        // The rendered file keeps the removal.
        let rendered = render(&config.forges);
        assert_eq!(Config::parse(&rendered).unwrap().forges, config.forges);
    }

    #[test]
    fn repo_sections_and_remote_urls() {
        let text = r#"
            [[forges]]
            kind = "forgejo"
            host = "git.example.org"
            clone_url = "ssh://git@{host}:2222/{owner}/{name}.git"

            [[forges]]
            kind = "gitlab"
            host = "gitlab.com"
            sections = ["authored_by_me"]

            [[repos]]
            host = "gitlab.com"
            repo = "group/sub/project"
            clone = "C:/src/project"

            [[repos]]
            host = "git.example.org"
            repo = "cora/review"
            remote = "https://git.example.org/cora/review.git"
        "#;
        let config = Config::parse(text).unwrap();
        assert_eq!(config.forges[0].sections, SectionKind::ALL);
        assert_eq!(
            config.forges[1].sections,
            [SectionKind::ChangesRequested, SectionKind::AuthoredByMe]
        );
        let nested = config.repos[0].repo_ref().unwrap();
        assert_eq!(
            (nested.owner.as_str(), nested.name.as_str()),
            ("group/sub", "project")
        );
        assert_eq!(
            config.remote_url(&nested),
            "git@gitlab.com:group/sub/project.git"
        );
        let review = config.repos[1].repo_ref().unwrap();
        assert_eq!(
            config.remote_url(&review),
            "https://git.example.org/cora/review.git"
        );
        let other = RepoRef::new("git.example.org", "cora", "other");
        assert_eq!(
            config.remote_url(&other),
            "ssh://git@git.example.org:2222/cora/other.git"
        );
    }

    #[test]
    fn unknown_fields_are_errors() {
        assert!(
            Config::parse("[[forges]]\nkind = \"github\"\nhost = \"x.y\"\ntoken = \"t\"").is_err()
        );
        assert!(Config::parse("[[forges]]\nkind = \"bitbucket\"\nhost = \"x.y\"").is_err());
    }

    fn workspace(repo: &str, path: &str) -> WorkspaceEntry {
        WorkspaceEntry {
            name: repo.into(),
            repos: vec![repo.into()],
            machine: "local".into(),
            path: path.into(),
            ..WorkspaceEntry::default()
        }
    }

    #[test]
    fn an_older_workspace_is_named_after_its_repository() {
        let config = Config::parse(
            "[[workspaces]]\nrepo = \"o/a\"\npath = \"/a\"\npreferred = true\n\n\
             [[workspaces]]\nhost = \"gitlab.com\"\nrepo = \"/group/sub/b/\"\npath = \"/b\"\n",
        )
        .unwrap();
        assert_eq!(
            config.workspaces,
            [
                WorkspaceEntry {
                    preferred: true,
                    ..workspace("o/a", "/a")
                },
                WorkspaceEntry {
                    name: "group/sub/b".into(),
                    repos: vec!["gitlab.com/group/sub/b".into()],
                    ..workspace("", "/b")
                },
            ]
        );
        for bad in [
            "[[workspaces]]\npath = \"/a\"\n",
            "[[workspaces]]\nname = \"x\"\nhost = \"github.com\"\npath = \"/a\"\n",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn workspaces_round_trip_and_keep_the_comments() {
        let dir = scratch("workspaces");
        let path = dir.join("config.toml");
        let mine = format!(
            "{}\n# my note about workspaces\n[[workspaces]]\n# the main one\nrepo = \"o/a\"\n\
             machine = \"local\"\npath = \"C:/src/a\"\n\n[[workspaces]]\nrepo = \"o/gone\"\n\
             path = \"/x\"\n\n[[workspaces]]\n# fandom's own\nname = \"fandom\"\n\
             repos = [ \"o/live-mcp\",  \"gitlab.com/g/flabs\" ] # spaced as I like\n\
             machine = \"fandom\"\npath = \"~/dev/fandom/live-mcp\"\n",
            render(&[github()])
        );
        std::fs::write(&path, &mine).unwrap();
        let config = Config::parse(&mine).unwrap();
        assert_eq!(config.workspaces[1].machine, "local", "local by default");
        assert_eq!(
            config.workspaces[2].repos,
            ["o/live-mcp", "gitlab.com/g/flabs"]
        );

        let mut kept = config.workspaces[0].clone();
        kept.allow_commands = true;
        kept.prompt = Some("/code-review {url}\nthen \"more\"".into());
        kept.workdir = Some("C:/src/me".into());
        kept.repos.push("github.com/o/a2".into());
        let fandom = WorkspaceEntry {
            workdir: Some("~/dev/flabs".into()),
            ..config.workspaces[2].clone()
        };
        let added = WorkspaceEntry {
            name: "devbox b".into(),
            repos: vec!["github.com/o/b".into()],
            machine: "devbox".into(),
            command: Some("claude --model opus".into()),
            preferred: true,
            ..workspace("o/b", "~/src/b")
        };
        // Tables are kept by position: the second becomes another workspace.
        let other = WorkspaceEntry {
            name: "other".into(),
            repos: vec!["o/other".into()],
            ..config.workspaces[1].clone()
        };
        let saved = [kept.clone(), other, fandom.clone(), added.clone()];
        save_workspaces(&path, &saved).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my note about workspaces"), "{text}");
        assert!(text.contains("# the main one\nname = \"o/a\"\n"), "{text}");
        assert!(text.contains("# fandom's own"), "{text}");
        assert!(
            text.contains("repos = [ \"o/live-mcp\",  \"gitlab.com/g/flabs\" ] # spaced as I like"),
            "an unchanged list keeps its formatting: {text}"
        );
        assert!(text.contains("# One [[forges]] per forge account."));
        assert!(!text.contains("o/gone"));
        assert!(!text.contains("\nrepo = "), "the older key is gone: {text}");
        let back = Config::parse(&text).unwrap();
        assert_eq!(back.workspaces, saved);
        assert_eq!(back.forges, [github()], "the rest is as it was");

        save_workspaces(&path, &[]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(Config::parse(&text).unwrap().workspaces.is_empty());
        assert!(text.contains("# One [[forges]] per forge account."));

        let fresh = dir.join("new").join("config.toml");
        save_workspaces(&fresh, &[workspace("o/c", "/c")]).unwrap();
        let back = Config::parse(&std::fs::read_to_string(&fresh).unwrap()).unwrap();
        assert_eq!(back.workspaces, [workspace("o/c", "/c")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspaces_match_their_repository() {
        let repo = RepoRef::new("github.com", "o", "a");
        assert!(workspace("o/a", "/a").is_for(&repo));
        assert!(workspace("O/A/", "/a").is_for(&repo), "ignoring case");
        assert!(workspace("github.com/o/a", "/a").is_for(&repo));
        assert!(!workspace("o/b", "/a").is_for(&repo));
        assert!(!workspace("gitlab.com/o/a", "/a").is_for(&repo));
        let none = WorkspaceEntry {
            repos: Vec::new(),
            ..workspace("o/a", "/a")
        };
        assert!(!none.is_for(&repo), "an empty list names none");
        let nested = RepoRef::new("gitlab.com", "group/sub", "a");
        assert!(workspace("group/sub/a", "/a").is_for(&nested));
        assert!(workspace("gitlab.com/group/sub/a", "/a").is_for(&nested));
        // A group spelled like a host on another forge is not the pinned
        // repository.
        let lookalike = RepoRef::new("git.evil.test", "github.com/o", "a");
        assert!(!workspace("github.com/o/a", "/a").is_for(&lookalike));
        assert!(workspace("github.com/o/a", "/a").is_for(&repo));
        let intranet = RepoRef::new("forgejo", "o", "a");
        assert!(workspace("forgejo/o/a", "/a").is_for(&intranet));
        assert_eq!(repo_pattern(&nested), "gitlab.com/group/sub/a");
        assert_eq!(pinned_repo("gitlab.com/group/sub/a"), Some(nested));
        assert_eq!(
            pinned_repo("git.example.org:2222/o/a/"),
            Some(RepoRef::new("git.example.org:2222", "o", "a"))
        );
        for unpinned in ["o/a", "group/sub/a", "github.com/a", "github.com//a"] {
            assert_eq!(pinned_repo(unpinned), None, "{unpinned}");
        }
        assert_eq!(workspace("o/a", "/a").command(), "claude");
    }

    const WITH_REPOS: &str = "# top note\n\
        [[forges]]\nkind = \"github\"\nhost = \"github.com\"\n\n\
        # the first one\n[[repos]]\nhost = \"github.com\"\nrepo = \"o/a\"\nclone = \"C:/src/a\"\n\n\
        [[repos]] # the second\nhost = \"github.com\"\nrepo = \"o/b\"\n\n\
        [[repos]]\nhost = \"gitlab.com\"\nrepo = \"o/a\"\n\n\
        [[workspaces]]\nrepo = \"o/a\"\npath = \"/a\"\n";

    #[test]
    fn without_repo_removes_only_the_matching_table() {
        let repo = RepoRef::new("github.com", "o", "a");
        let text = without_repo(WITH_REPOS, &repo).unwrap();
        let config = Config::parse(&text).unwrap();
        let left: Vec<_> = config
            .repos
            .iter()
            .map(|r| (r.host.as_str(), r.repo.as_str()))
            .collect();
        assert_eq!(left, [("github.com", "o/b"), ("gitlab.com", "o/a")]);
        assert!(!text.contains("C:/src/a"), "{text}");
        assert!(text.contains("# top note"), "{text}");
        assert!(text.contains("# the second"), "{text}");
        assert_eq!(config.workspaces.len(), 1, "other tables stay");
        assert_eq!(config.forges.len(), 1);
    }

    #[test]
    fn without_repo_drops_the_key_with_the_last_table_and_ignores_absent_repos() {
        let one = "# note\n[[forges]]\nkind = \"github\"\nhost = \"github.com\"\n\n\
                   # about a\n[[repos]]\nhost = \"github.com\"\nrepo = \"o/a\"\n";
        let text = without_repo(one, &RepoRef::new("github.com", "o", "a")).unwrap();
        assert!(!text.contains("repos"), "{text}");
        assert!(
            text.contains("# note") && text.contains("[[forges]]"),
            "{text}"
        );
        for absent in [
            RepoRef::new("github.com", "o", "other"),
            RepoRef::new("gitlab.com", "o", "b"),
        ] {
            assert_eq!(without_repo(WITH_REPOS, &absent).unwrap(), WITH_REPOS);
        }
        assert_eq!(
            without_repo("# nothing\n", &RepoRef::new("github.com", "o", "a")).unwrap(),
            "# nothing\n"
        );
    }

    #[test]
    fn without_repo_rejects_a_malformed_file() {
        let repo = RepoRef::new("github.com", "o", "a");
        assert!(without_repo("[[repos]\nhost =", &repo).is_err());
        assert!(without_repo("repos = [1, 2]\n", &repo).is_err());
    }

    #[test]
    fn remove_repo_rewrites_the_file_and_leaves_a_missing_one() {
        let dir = scratch("remove-repo");
        let path = dir.join("config.toml");
        std::fs::write(&path, WITH_REPOS).unwrap();
        remove_repo(&path, &RepoRef::new("github.com", "o", "b")).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("o/b"), "{text}");
        assert!(text.contains("# the first one"), "{text}");
        let missing = dir.join("none.toml");
        remove_repo(&missing, &RepoRef::new("github.com", "o", "b")).unwrap();
        assert!(!missing.exists());
        std::fs::write(&path, "[[repos").unwrap();
        assert!(remove_repo(&path, &RepoRef::new("github.com", "o", "b")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hosts_from_cli_status() {
        let gh = "github.com\n  ✓ Logged in to github.com account Lovelace (keyring)\n  - Active account: true\n";
        assert_eq!(logged_in_hosts(gh), ["github.com"]);
        let glab = "gitlab.com\n  ✓ Logged in to gitlab.com as Lovelace (C:\\config.yml)\n";
        assert_eq!(logged_in_hosts(glab), ["gitlab.com"]);
        assert!(logged_in_hosts("You are not logged into any GitHub hosts.").is_empty());
    }
}
