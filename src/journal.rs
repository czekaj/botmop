//! Versioned, per-user state. One exclusive writer, atomic snapshots, synced
//! intent before touching a checkout. Read-only commands never create state.
use crate::{
    artifact::Kind,
    clock::Awake,
    copies,
    disk::{self, Copies, Identity, Stamp},
    git::{self, Owner, Tree},
    job,
    policy::{UNDO, Watch},
    progress,
    provider::{Merge, Remote},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File, Metadata, TryLockError},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Target {
    pub tree: Tree,
    pub rel: PathBuf,
    pub kind: Kind,
    pub digest: String,
    pub parent_id: Identity,
    pub root_id: Identity,
    pub bytes: u64,
    /// Only for adding up estimates. It isn't saved.
    #[serde(skip)]
    pub copies: Copies,
    /// Only selectable by hand. Never a grant for a queue or a rule.
    #[serde(skip)]
    pub review: Option<String>,
    /// What its check couldn't tell, for whoever chooses it.
    #[serde(skip)]
    pub note: Option<&'static str>,
}
impl Target {
    /// The space that cleaning all of these together frees.
    pub fn together<'a>(all: impl IntoIterator<Item = &'a Self>) -> u64 {
        disk::together(all.into_iter().map(|t| (t.bytes, &t.copies)))
    }
    /// The part of it that their own estimates leave out.
    pub fn shared<'a>(all: impl IntoIterator<Item = &'a Self> + Clone) -> u64 {
        let alone = all.clone().into_iter().map(|t| t.bytes).sum();
        Self::together(all).saturating_sub(alone)
    }
    pub fn path(&self) -> PathBuf {
        self.tree.path.join(&self.rel)
    }
    /// Whether it's an install that can hold someone's own file in a package.
    pub fn unsure(&self) -> bool {
        use crate::artifact::{npm, pnpm};
        [Some(npm::UNSURE), Some(pnpm::UNSURE)].contains(&self.note)
    }
    /// Whether someone who approved this knew as much as a later look `found`.
    /// Its files are the same, but pnpm's store may be gone since, or an earlier
    /// Botmop didn't check them as closely.
    pub fn informed(&self, found: &Self) -> Result<()> {
        ensure!(self.unsure() || !found.unsure(), "store_changed");
        Ok(())
    }
    /// As versions up to 0.3.20 noted it, for digests that outlast an update.
    pub fn numbered(&self) -> Self {
        Self {
            tree: self.tree.numbered(),
            root_id: self.root_id.numbers(),
            ..self.clone()
        }
    }
    /// What has to stay the same until cleanup. The size estimate doesn't:
    /// on APFS, cleaning one copy of a file changes the estimate for others.
    pub fn approved(&self) -> impl PartialEq + Serialize {
        let Self {
            tree,
            rel,
            kind,
            digest,
            parent_id,
            root_id,
            bytes: _,
            copies: _,
            review: _,
            note: _,
        } = self;
        (tree, rel, kind, digest, parent_id, root_id)
    }
}
impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        self.review == other.review && self.approved() == other.approved()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pending {
    #[serde(default)]
    pub method: crate::removal::Method,
    pub target: Target,
    pub created: u64,
    pub days: u64,
    /// The Botmop that wrote this. Versions up to 0.3.20 didn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whoever approved it knew that Botmop couldn't confirm every file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsure: bool,
}
impl Pending {
    pub fn known(&self) -> Result<()> {
        ensure!(
            self.target.kind.known(),
            "This is a type of folder that Botmop {VERSION} doesn't know, so it leaves it alone. {} to clean it",
            install(self.version.as_deref())
        );
        Ok(())
    }
}
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The parts of a version such as `0.3.21`, when it is one.
fn parts(version: &str) -> Option<Vec<u64>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}
/// Which Botmop to install for something that this one can't read.
fn install(wrote: Option<&str>) -> String {
    match wrote.filter(|v| parts(v) > parts(VERSION)) {
        Some(version) => format!("Install Botmop {version} or newer"),
        None => "Install the newest Botmop".into(),
    }
}
/// Say why the journal can't be read. One that a newer Botmop wrote can hold
/// what this one has never heard of.
fn unreadable(saved: &[u8], why: anyhow::Error) -> anyhow::Error {
    let saved: Option<serde_json::Value> = serde_json::from_slice(saved).ok();
    let wrote = |list: &str| {
        let entries = saved.as_ref().and_then(|s| s[list].as_array());
        let versions = entries.into_iter().flatten().map(|e| e["version"].as_str());
        versions.flatten().max_by_key(|v| parts(v))
    };
    let wrote = [wrote("receipts"), wrote("queue")].into_iter().flatten();
    let newest = wrote.max_by_key(|v| parts(v));
    match newest.filter(|v| parts(v) > parts(VERSION)) {
        Some(version) => anyhow::anyhow!(
            "Botmop {version} wrote its history here, and Botmop {VERSION} can't read all of it. Install Botmop {version} or newer. Nothing was changed"
        ),
        None => why.context("unreadable journal, cleanup stopped"),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Action {
    Outputs {
        paths: Vec<PathBuf>,
        downloads: bool,
        #[serde(default = "default_days")]
        days: u64,
        #[serde(default)]
        method: crate::removal::Method,
    },
    Merged {
        remote: Remote,
        base: String,
        prefix: String,
        existing: bool,
        /// Rules approved before this existed still refuse every extra file.
        #[serde(default)]
        generated: bool,
        /// A rule has this or covers ordinary worktrees, as every rule
        /// approved before this existed does. `prefix` is empty beside it.
        /// That matches nothing, so an earlier Botmop that doesn't know this
        /// field can't take the rule for one about ordinary worktrees.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agents: Option<Agents>,
        /// The work has to reach the base branch on this computer. Otherwise
        /// GitHub has to show a merged PR. An earlier Botmop that doesn't
        /// know this field finds no repository in `remote` and skips the rule.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        local: bool,
        /// Ignored files that Botmop can't verify go too, once it has a copy
        /// of them. An earlier Botmop that doesn't know this field drops it
        /// and keeps such a worktree.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ignored: bool,
    },
}
/// The Codex and Claude Code worktrees that a merged rule covers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agents {
    /// Empty for every branch, whatever its name.
    pub prefix: String,
    /// Quiet days before a worktree goes.
    pub days: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub created: u64,
    pub repo: PathBuf,
    pub repo_id: Identity,
    pub root: PathBuf,
    pub root_id: Identity,
    pub action: Action,
    /// Stands for the automatic setting during a run. It isn't saved.
    #[serde(skip)]
    pub auto: bool,
}
/// Automatic cleanup of the Codex and Claude Code worktrees in the projects a
/// person chose. An earlier Botmop refuses a journal that has it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Auto {
    pub since: u64,
    /// Quiet days before a worktree goes.
    pub days: u64,
    pub projects: Vec<Project>,
    /// Projects a person saw and left out, so nobody mentions them again.
    #[serde(default)]
    pub left_out: Vec<PathBuf>,
    /// The agent or script that turned it on, or nothing for a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub repo: PathBuf,
    pub repo_id: Identity,
    /// The branch that work is merged into, such as `main`.
    pub base: String,
    /// Where its pull requests are, from the first time GitHub could be read.
    #[serde(default)]
    pub remote: Option<Remote>,
    /// Longer than the setting's, when a person had chosen so for this one.
    #[serde(default)]
    pub days: Option<u64>,
}
impl Project {
    pub fn find(repo: &Path) -> Result<Self> {
        Ok(Self {
            repo_id: disk::identity(&repo.join(".git"))?.numbers(),
            base: git::main_branch(repo)?,
            repo: repo.into(),
            remote: None,
            days: None,
        })
    }
}
const AUTO: &str = "auto-";
impl Auto {
    /// What the setting allows in one project, in the form of a rule.
    pub fn rule(&self, p: &Project) -> Rule {
        Rule {
            id: format!("{AUTO}{}", crate::id(p.repo.as_os_str().as_encoded_bytes())),
            created: self.since,
            repo: p.repo.clone(),
            repo_id: p.repo_id.clone(),
            root: p.repo.clone(),
            root_id: p.repo_id.clone(),
            action: Action::Merged {
                remote: p.remote.clone().unwrap_or_default(),
                base: p.base.clone(),
                prefix: String::new(),
                existing: true,
                generated: true,
                agents: Some(Agents {
                    prefix: String::new(),
                    days: self.days.max(p.days.unwrap_or(0)),
                }),
                local: false,
                ignored: true,
            },
            auto: true,
        }
    }
}
impl Auto {
    /// Whether this setting also takes every worktree that an older rule
    /// would, whatever its branch. A rule for some branches, another main
    /// branch, build folders or a person's own worktrees stays.
    pub fn replaces(&self, rule: &Rule) -> bool {
        let Action::Merged {
            base,
            agents: Some(agents),
            ..
        } = &rule.action
        else {
            return false;
        };
        let same =
            |p: &Project| (&p.repo, &p.repo_id, &p.base) == (&rule.repo, &rule.repo_id, base);
        agents.prefix.is_empty() && !rule.auto && self.projects.iter().any(same)
    }
    /// Wait as long as the rules it replaces, where that is longer.
    pub fn keep_waits(&mut self, rules: &[Rule]) {
        let replaced: Vec<_> = rules.iter().filter(|r| self.replaces(r)).collect();
        for project in &mut self.projects {
            let own = replaced.iter().filter(|r| r.repo == project.repo);
            let own = own.filter_map(|r| match &r.action {
                Action::Merged { agents, .. } => agents.as_ref().map(|a| a.days),
                Action::Outputs { .. } => None,
            });
            project.days = own.chain(project.days).max().filter(|days| *days > 3);
        }
    }
}
fn default_days() -> u64 {
    crate::policy::OUTPUT_WAIT / crate::policy::DAY
}
impl Rule {
    pub fn valid(&self) -> Result<()> {
        ensure!(
            disk::identity(&self.repo.join(".git"))? == self.repo_id
                && (self.auto || disk::identity(&self.root)? == self.root_id),
            "rule locations changed"
        );
        Ok(())
    }
    pub fn covers(&self, t: &Tree) -> bool {
        let place = if self.auto {
            // Only in the agents' own folders. Nothing says for sure who made
            // one there, because an agent forgets its chats after a while. A
            // worktree anywhere else stays.
            matches!(t.owner, Owner::Codex | Owner::Claude)
        } else {
            t.path.starts_with(&self.root) && t.path != self.root
        };
        self.repo == t.repo && self.repo_id == t.repo_id && place
    }
    /// Whether ignored files that Botmop can't verify go with a worktree once
    /// it has a copy of them.
    pub fn copies_ignored(&self) -> bool {
        matches!(self.action, Action::Merged { ignored: true, .. })
    }
    /// Whether this rule goes by the sessions that hooks report. When the
    /// repository can't say who made its worktrees, it might.
    pub fn needs_hooks(&self) -> bool {
        let agents = matches!(
            self.action,
            Action::Merged {
                agents: Some(_),
                ..
            }
        );
        let made = |t: Result<Tree>| t.is_ok_and(|t| self.covers(&t) && t.owner != Owner::Git);
        // An agent can make its first one there later.
        let codex = || Some(std::env::home_dir()?.join(".codex/worktrees"));
        let places = [
            Some(self.repo.join(".claude/worktrees")),
            git::codex_worktrees().or_else(codex),
        ];
        let mut places = places.into_iter().flatten();
        agents
            || git::agent_folder(&self.root) != (false, false)
            || places.any(|place| place.starts_with(&self.root))
            || git::list(&self.repo).map_or(true, |mut trees| trees.any(made))
    }
    /// Whether an earlier Botmop dropped a part of this rule that it doesn't
    /// know. The rule covers nothing then.
    pub fn incomplete(&self) -> bool {
        match &self.action {
            Action::Merged {
                remote,
                prefix,
                agents,
                local,
                ..
            } => (agents.is_none() && prefix.is_empty()) || (!local && remote.name.is_empty()),
            Action::Outputs { .. } => false,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Evidence {
    PullRequest(Merge),
    /// For a person's own removal, `tip` is where the base was. For a rule
    /// it's the commit the base moved to when it took the work.
    Integrated {
        base: String,
        tip: String,
        days: u64,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Retirement {
    pub grant: Option<String>,
    pub evidence: Evidence,
    pub digest: String,
    /// Build and package folders that go with the worktree.
    #[serde(default)]
    pub generated: BTreeMap<PathBuf, String>,
    /// Other caches go too, and the copy of the local files leaves them out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub caches: bool,
    pub recovery_ref: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Intent,
    Staged,
    Held,
    Removing,
    Removed,
    Trashed,
    Restored,
}
/// The folder above a cleaned folder. Moving a folder out updates its
/// timestamps, which would otherwise look like someone working there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Left {
    /// The last change that wasn't Botmop's.
    pub changed: u64,
    pub stamp: Stamp,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub id: String,
    pub tree: Tree,
    pub output: Option<Target>,
    pub retirement: Option<Retirement>,
    pub phase: Phase,
    pub created: u64,
    pub changed: u64,
    pub observed_delta: Option<i64>,
    #[serde(default)]
    pub trash_path: Option<PathBuf>,
    #[serde(default)]
    pub left: Option<Left>,
    /// The estimated space of a whole worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// The worktree that a restore made again from the commit: its folder and
    /// the one Git has for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remade: Option<(Identity, Identity)>,
    /// How long the computer had been awake when the undo hour began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awake: Option<Awake>,
    /// Someone asked to have this back. That is noted before anything moves,
    /// so whoever finds it still pending can finish it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wanted: bool,
    /// Someone closed this with `botmop discard` while the copy still had local
    /// files that aren't back, so nothing goes on with it by itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
    /// The Botmop that last wrote this. Versions up to 0.3.20 didn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The installs in it that can hold someone's own file in a package. Once
    /// this is restored, only those that went.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsure: Vec<PathBuf>,
}
impl Receipt {
    /// Fails for an entry about a type of folder that only a newer Botmop
    /// knows. Nothing may change such an entry, or the folder it is about.
    pub fn known(&self) -> Result<()> {
        ensure!(
            self.output.as_ref().is_none_or(|o| o.kind.known()),
            "{} is about a type of folder that Botmop {VERSION} doesn't know, so it leaves it alone. {} to restore or finish it",
            self.id,
            install(self.version.as_deref())
        );
        Ok(())
    }
    /// Whether the automatic setting took this, not a person or a rule.
    pub fn auto(&self) -> bool {
        let grant = self.retirement.as_ref().and_then(|r| r.grant.as_ref());
        grant.is_some_and(|id| id.starts_with(AUTO))
    }
    /// From when a check may delete what is set aside, as it looks at `now`.
    /// Nobody can undo while the computer sleeps, so that doesn't count.
    pub fn due(&self, now: u64, awake: &Awake) -> u64 {
        let up = self.awake.as_ref().map_or(UNDO, |then| awake.since(then));
        let hour = self.changed + UNDO;
        match UNDO.saturating_sub(up) {
            0 => hour,
            left => hour.max(now + left),
        }
    }
    pub fn source(&self) -> PathBuf {
        self.output
            .as_ref()
            .map_or_else(|| self.tree.path.clone(), Target::path)
    }
    pub fn pending(&self) -> bool {
        !matches!(
            self.phase,
            Phase::Removed | Phase::Trashed | Phase::Restored
        )
    }
    /// Whether the cleanup stopped before anything moved. `dir` is where Botmop
    /// sets things aside.
    pub fn untouched(&self, dir: &Path) -> bool {
        let aside = !disk::vacant(&dir.join(&self.id));
        self.phase == Phase::Intent && !aside && !disk::vacant(&self.source())
    }
    /// Whether the very folder that Botmop took is back where it was. The phase
    /// doesn't say so yet when whoever brought it back was stopped right then.
    pub fn in_place(&self) -> bool {
        let is = |path: &Path, id: &Identity| disk::identity(path).is_ok_and(|at| at == *id);
        let t = &self.tree;
        match &self.output {
            Some(folder) => is(&folder.path(), &folder.root_id),
            None => is(&t.path, &t.root_id) && is(&t.admin, &t.admin_id),
        }
    }
    /// Whether a worktree is back in its folder while its cleanup is still
    /// open. The removal had begun by then, so some of its files can be missing.
    pub fn partly_back(&self) -> bool {
        self.output.is_none() && self.phase == Phase::Removing && self.in_place()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub version: u32,
    #[serde(default)]
    pub default_method: Option<crate::removal::Method>,
    pub paused: bool,
    pub pins: BTreeSet<String>,
    pub rules: Vec<Rule>,
    pub queue: Vec<Pending>,
    pub watches: BTreeMap<String, Watch>,
    pub receipts: Vec<Receipt>,
    /// The open sessions at each worktree's path. Since 0.3.20, each also names
    /// the worktree it's in, after an `@`. Earlier versions take that for a
    /// part of its name and wait for it.
    pub sessions: BTreeMap<PathBuf, BTreeSet<String>>,
    /// When the last session in a worktree ended, by its path. Since 0.3.20,
    /// also by the path, an `@` and the worktree, because two can have had the
    /// same path. Earlier versions never look that one up.
    pub released: BTreeMap<PathBuf, (Identity, u64)>,
    /// When the last session event came that couldn't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damaged: Option<u64>,
    pub last_run: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<Auto>,
}
/// Where `released` keeps the time for a worktree.
fn released_as(t: &Tree) -> impl Iterator<Item = PathBuf> {
    let own = t.itself().map(|tree| {
        let mut key = t.path.clone().into_os_string();
        key.push(format!("@{tree}"));
        key.into()
    });
    [Some(t.path.clone()), own.ok()].into_iter().flatten()
}
impl State {
    /// The rule that allowed something, if it still stands.
    pub fn rule(&self, id: &str) -> Option<Rule> {
        let auto = self.auto.iter();
        let auto = auto.flat_map(|a| a.projects.iter().map(|p| a.rule(p)));
        self.rules.iter().cloned().chain(auto).find(|r| r.id == id)
    }
    pub fn release_time(&self, t: &Tree) -> Option<u64> {
        let all = released_as(t).filter_map(|key| self.released.get(&key));
        let own = all.filter(|(id, _)| *id == t.root_id);
        own.map(|(_, time)| *time).max()
    }
    /// A session starts here, so the last end doesn't count any more. Any other
    /// worktree keeps its own.
    fn occupy(&mut self, t: &Tree) {
        for key in released_as(t) {
            if self.released.get(&key).is_some_and(|r| r.0 == t.root_id) {
                self.released.remove(&key);
            }
        }
    }
    fn release(&mut self, t: &Tree, now: u64) {
        for key in released_as(t) {
            self.released.insert(key, (t.root_id.clone(), now));
        }
    }
    /// The last time that a session here ended, or could have. An event that
    /// can't be read may be about any worktree.
    pub fn session_end(&self, t: &Tree) -> Option<u64> {
        self.release_time(t).max(self.damaged)
    }
    pub fn session(&mut self, t: &Tree, id: String, start: bool, now: u64) {
        let open = self.sessions.entry(t.path.clone()).or_default();
        let named = t.itself().map(|tree| format!("{id}@{tree}"));
        let named = named.unwrap_or_else(|_| id.clone());
        if start {
            open.insert(named);
            self.occupy(t);
            self.freeze(Some(&t.id()));
        } else if open.remove(&named) | open.remove(&id) && !self.active(t) {
            self.release(t, now);
        }
    }
    /// When something other than Botmop last changed this folder. Any change
    /// after Botmop's own gives it new timestamps, so it counts again.
    pub fn changed(&self, folder: &Metadata) -> u64 {
        let own = self.receipts.iter().rev().find_map(|r| {
            let left = r.left.as_ref()?;
            let same = left.stamp == Stamp::from(folder)
                && r.output.as_ref()?.parent_id == Identity::from(folder);
            same.then_some(left.changed)
        });
        own.unwrap_or_else(|| disk::latest(folder))
    }
    /// Whether a session is open in this worktree, as far as hooks told. One
    /// that started in a worktree which Botmop removed since doesn't count for
    /// the next one at its path. Any other counts, also when it doesn't say
    /// which worktree it's in.
    pub fn active(&self, t: &Tree) -> bool {
        self.active_at(&t.path, t)
    }
    /// As `active`, for sessions recorded at the path where the worktree was or
    /// will be.
    pub fn active_at(&self, path: &Path, t: &Tree) -> bool {
        let here = t.itself().ok();
        let sessions = self.sessions.get(path).into_iter().flatten();
        let mut within = sessions.map(|s| s.split_once('@').map(|(_, tree)| tree));
        within.any(|tree| tree.is_none_or(|tree| here.as_deref() == Some(tree) || !self.gone(tree)))
    }
    /// Whether Botmop removed this worktree. The one that a restore makes from
    /// the commit is another one.
    fn gone(&self, tree: &str) -> bool {
        self.receipts.iter().any(|r| {
            r.output.is_none()
                && (r.phase == Phase::Removed || (r.phase == Phase::Restored && r.remade.is_some()))
                && r.tree.itself().is_ok_and(|of| of == tree)
        })
    }
    /// A person says that every session in this worktree is over.
    pub fn clear_sessions(&mut self, t: &Tree, now: u64) {
        self.sessions.remove(&t.path);
        self.release(t, now);
    }
    fn replay(&mut self, log: &File) -> Result<bool> {
        let mut events = vec![];
        let written = disk::latest(&log.metadata()?);
        log.take(64 * 1024 * 1024).read_to_end(&mut events)?;
        for line in events.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            if let Ok(e) = serde_json::from_slice::<Event>(line) {
                self.session(&e.tree, e.session, e.start, e.at);
            } else {
                // A session may have started anywhere, so wait everywhere.
                self.released.clear();
                self.damaged = self.damaged.max(Some(written));
                self.freeze(None);
            }
        }
        Ok(!events.is_empty())
    }
    pub fn held(&self, t: &Tree) -> Option<&'static str> {
        if self.paused {
            return Some("paused");
        }
        if self.pins.contains(&t.id()) {
            return Some("kept");
        }
        if self.active(t) {
            return Some("session_open");
        }
        let mut all = self.receipts.iter();
        let open = all.find(|r| r.pending() && r.tree.admin_id == t.admin_id)?;
        Some(match open.partly_back() {
            true => "partly_back",
            false => "staged",
        })
    }
    pub fn freeze(&mut self, tree: Option<&str>) {
        self.watches
            .retain(|key, _| tree.is_some_and(|id| !key.contains(id)));
        self.queue
            .retain(|p| tree.is_some_and(|id| id != p.target.tree.id()));
        for r in &mut self.receipts {
            let ours = r.phase == Phase::Staged && r.known().is_ok();
            if ours && tree.is_none_or(|id| id == r.tree.id()) {
                r.phase = Phase::Held;
            }
        }
    }
}

/// The right to change what Botmop keeps. Only one command has it at a time.
///
/// A run can take a long time. It lets go whenever it only reads, and makes way
/// between two files that it deletes, so that someone can bring a worktree back
/// meanwhile. Three files carry the locks, and the system drops those when a
/// command ends in any way:
///
/// - `lock` is the right to write. Every version of Botmop goes by it.
/// - `run` is held for as long as a command goes on, also while it reads, so
///   that only an undo can come in between.
/// - `undo` is held by whoever brings something back, from before it waits for
///   `lock`. The run sees that and makes way.
pub struct Journal {
    pub dir: PathBuf,
    pub data: State,
    lock: Lock,
    part: Part,
    /// The receipt that this command works on.
    at: Option<usize>,
    /// The journal as this last read or wrote it.
    seen: Option<(Identity, Stamp)>,
    /// Why nothing may be written or deleted. That is so from the moment this
    /// lets go of `lock` until it has it again and has read the journal again.
    /// When either fails, it stays so.
    broken: Option<&'static str>,
}
enum Part {
    Run { _run: Lock, undo: Lock },
    Undo { _undo: Lock },
}
/// An open file whose lock ends when this goes. Closing the file isn't enough:
/// when this process is starting a program at that moment, its copy of the open
/// file keeps the lock until that program runs. Others would read that as a
/// Botmop command that is still at work.
#[derive(Debug)]
pub struct Lock(File);
impl std::ops::Deref for Lock {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        // This ends the lock for every copy of the open file.
        self.0.unlock().ok();
    }
}
/// Ends the work on a worktree that someone brought back meanwhile.
pub const BROUGHT_BACK: &str = "brought_back";
/// Ends everything, because nobody knows what someone else wrote meanwhile.
pub const LOST: &str =
    "Botmop couldn't read its records again, so it stopped before changing anything else";
/// How long an undo waits for a run to make way. The longest step of a run
/// that can't stop halfway is Git removing a large worktree.
const UNDO_WAITS: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 60 });
/// The same for a command that doesn't know about undo, such as an earlier
/// Botmop.
const OTHERS_WAIT: Duration = Duration::from_secs(3);
const LOCK: &str = "lock";
const RUN: &str = "run";
const UNDO_ASKS: &str = "undo";
pub fn location() -> Result<PathBuf> {
    let path = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or(
            std::env::home_dir()
                .context("no home")?
                .join(".local/state"),
        )
        .join("botmop");
    ensure!(
        path.is_absolute() && disk::valid_path(&path),
        "expected an absolute state directory"
    );
    Ok(path)
}
fn validate(dir: &Path) -> Result<()> {
    disk::identity(dir)?;
    ensure!(
        dir.metadata()?.mode() & 0o077 == 0,
        "state directory must be private (0700)"
    );
    Ok(())
}
/// Create the private folder. Development builds can't on a personal computer.
fn prepare(dir: &Path) -> Result<()> {
    if cfg!(debug_assertions) {
        crate::disposable::check()?;
    }
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    validate(dir)
}
fn private(path: &Path) -> Result<Lock> {
    let mut options = File::options();
    options.read(true).append(true).create(true).mode(0o600);
    Ok(Lock(options.custom_flags(libc::O_NOFOLLOW).open(path)?))
}

/// Replace a private file in one step.
pub fn store(dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    prepare(dir)?;
    // Only the owner can read a temporary file, and renaming keeps that.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, value)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name))?;
    Ok(())
}

/// Copies of the agents' settings from before Botmop removed its hooks.
pub const CLAUDE_COPY: &str = "claude-settings.json";
pub const CODEX_COPY: &str = "codex-hooks.json";

/// What the last `botmop run` did. A run can fail before it can change the
/// journal, so this has its own file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Check {
    pub at: u64,
    pub failure: Option<String>,
    pub events: Vec<String>,
    /// What automatic cleanup left for now, and why.
    #[serde(default)]
    pub waiting: Vec<Waiting>,
    /// What keeps automatic cleanup from checking everything it covers.
    #[serde(default)]
    pub problems: Vec<String>,
    /// Since when each check has failed or had such a problem.
    #[serde(default)]
    pub failing: Option<u64>,
    /// Whether the desktop showed a notice about that.
    #[serde(default)]
    pub told: bool,
    /// How long the computer had been awake.
    #[serde(default)]
    pub awake: Awake,
    /// Whether the background job started it.
    #[serde(default)]
    pub job: bool,
}
/// A worktree that automatic cleanup covers and left for now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Waiting {
    pub tree: Tree,
    pub code: String,
    /// The same in words.
    pub text: String,
}
impl Check {
    const FILE: &str = "last-check.json";
    /// Wait until no other run is between reading the last check and saving
    /// its own. It's this one's turn until the lock is dropped.
    pub fn turn(dir: &Path) -> Result<Lock> {
        let turn = Lock(File::open(dir)?);
        turn.lock()?;
        Ok(turn)
    }
    pub fn save(&self, dir: &Path) -> Result<()> {
        store(dir, Self::FILE, self)
    }
    /// Go on from the check before this one.
    pub fn follow(&mut self, before: Option<&Self>) {
        self.awake = Awake::now();
        if self.failure.is_none() && self.problems.is_empty() {
            (self.failing, self.told) = (None, false);
            return;
        }
        let since = before.and_then(|b| b.failing);
        self.failing = since.filter(|at| *at <= self.at).or(Some(self.at));
        self.told = since.is_some() && before.is_some_and(|b| b.told);
    }
    /// For how long the checks have failed.
    pub fn failed_for(&self) -> u64 {
        self.failing.map_or(0, |since| self.at - since)
    }
    /// What went wrong, in one line.
    pub fn trouble(&self) -> Option<String> {
        let failed = self.failure.iter().chain(&self.problems);
        let all: Vec<&str> = failed.map(|s| s.trim_end_matches('.')).collect();
        (!all.is_empty()).then(|| all.join(". "))
    }
    pub fn load(dir: &Path) -> Option<Self> {
        let saved = disk::read(&dir.join(Self::FILE), 16 * 1024 * 1024).ok()?;
        serde_json::from_slice(&saved).ok()
    }
}

/// A session that started or ended. Agents give hooks about a second, so
/// events go to their own file instead of waiting for a running cleanup.
#[derive(Debug, Serialize, Deserialize)]
pub struct Event {
    pub tree: Tree,
    pub session: String,
    pub start: bool,
    pub at: u64,
}
/// Whether another Botmop command is at work now.
pub fn busy(dir: &Path) -> bool {
    held(dir, RUN) || held(dir, LOCK)
}
fn held(dir: &Path, name: &str) -> bool {
    let lock = File::open(dir.join(name)).map(Lock);
    lock.is_ok_and(|lock| soon(|| lock.try_lock_shared()).is_err())
}
/// Try to get a lock for so long. False when someone else still has it.
fn within(time: Duration, get: impl Fn() -> std::result::Result<(), TryLockError>) -> Result<bool> {
    let from = Instant::now();
    loop {
        match get() {
            Ok(()) => return Ok(true),
            Err(TryLockError::Error(e)) => return Err(e.into()),
            Err(TryLockError::WouldBlock) if from.elapsed() >= time => return Ok(false),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}
/// Whether an open lock is still the one that others find in the folder. Turning
/// Botmop off for good deletes the folder.
fn stands(dir: &Path, name: &str, lock: &File) -> bool {
    let (open, there) = (lock.metadata(), fs::symlink_metadata(dir.join(name)));
    matches!((open, there), (Ok(a), Ok(b)) if Identity::from(&a) == Identity::from(&b))
}
/// Try to get the lock a few times. Asking whether it's free takes it for a
/// moment, and so does starting a program.
fn soon<E>(get: impl Fn() -> std::result::Result<(), E>) -> std::result::Result<(), E> {
    for _ in 0..5 {
        if get().is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    get()
}
/// The lock is held only while reading or writing events.
fn events(dir: &Path) -> Result<Lock> {
    let log = private(&dir.join("sessions.jsonl"))?;
    log.lock()?;
    Ok(log)
}
pub fn record(dir: &Path, event: &Event) -> Result<()> {
    prepare(dir)?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    (&*events(dir)?).write_all(&line)?;
    Ok(())
}
/// Read the state with the events that the journal doesn't have yet.
pub fn load(dir: &Path) -> Result<State> {
    let log = if disk::vacant(&dir.join("sessions.jsonl")) {
        None
    } else {
        Some(events(dir)?)
    };
    let mut state = read(dir)?;
    if let Some(log) = log {
        state.replay(&log)?;
    }
    Ok(state)
}
/// Whether this has the form Botmop gives a receipt, which is also the name of
/// its folders, such as R000001.
pub fn receipt_id(id: &str) -> bool {
    id.starts_with('R') && id.bytes().all(|c| c.is_ascii_alphanumeric())
}
fn read(dir: &Path) -> Result<State> {
    if !disk::vacant(dir) {
        validate(dir)?;
    }
    let path = dir.join(JOURNAL);
    if disk::vacant(&path) {
        return Ok(State {
            version: 1,
            ..Default::default()
        });
    }
    let saved = disk::read(&path, 64 * 1024 * 1024)?;
    let mut state: State =
        serde_json::from_slice(&saved).map_err(|e| unreadable(&saved, e.into()))?;
    if !matches!(state.version, 1..=3) {
        let why = anyhow::anyhow!("unsupported journal version");
        return Err(unreadable(&saved, why));
    }
    for r in &mut state.receipts {
        ensure!(receipt_id(&r.id), "invalid receipt");
        // The folder itself goes last. If it's gone, Botmop only stopped
        // before it could save the result. One that is back in its place didn't
        // go. Then someone who brought it back was stopped. A new build can
        // have the number of the old folder, because Linux uses those again.
        // It has no pin, and one that someone brings back gets that first.
        let pinned = r.output.is_none() || state.pins.contains(&r.tree.id());
        let gone = || disk::vacant(&dir.join(&r.id)) && !(pinned && r.in_place());
        if r.phase == Phase::Removing && r.known().is_ok() && gone() {
            r.phase = Phase::Removed;
        }
    }
    Ok(state)
}
const JOURNAL: &str = "journal.json";
const WRITING: &str = "another Botmop command is writing state";
/// Tells one version of the journal from another. Each has its own file.
fn version(dir: &Path) -> Option<(Identity, Stamp)> {
    let m = fs::symlink_metadata(dir.join(JOURNAL)).ok()?;
    Some(((&m).into(), (&m).into()))
}
/// The other files that Botmop keeps beside it, and one that Finder leaves.
const FILES: [&str; 13] = [
    "last-check.json",
    "sessions.jsonl",
    "folders.json",
    "copies.json",
    "comparisons.json",
    "webhook.json",
    "scripts.json",
    "job.json",
    "log.txt",
    CLAUDE_COPY,
    CODEX_COPY,
    OFF,
    ".DS_Store",
];
const OFF: &str = "off";
/// Ask for automatic cleanup to be turned off. A run that has the journal
/// open sees this before it takes the next worktree, and so does a later one.
pub fn ask_off(dir: &Path) -> Result<()> {
    store(dir, OFF, &true)
}
impl Journal {
    pub fn off_asked(&self) -> bool {
        let path = self.dir.join(OFF);
        !disk::vacant(&path) && !disk::read(&path, 16).is_ok_and(|text| text == b"false")
    }
    pub(crate) fn off_done(&self) -> Result<()> {
        self.usable()?;
        if self.off_asked() {
            store(&self.dir, OFF, &false)?;
        }
        Ok(())
    }
    /// Every file change needs an open journal.
    pub fn open(dir: PathBuf) -> Result<Self> {
        loop {
            prepare(&dir)?;
            let run = private(&dir.join(RUN))?;
            soon(|| run.try_lock()).context(WRITING)?;
            let (lock, undo) = (private(&dir.join(LOCK))?, private(&dir.join(UNDO_ASKS))?);
            let from = Instant::now();
            loop {
                let asked = held(&dir, UNDO_ASKS);
                if soon(|| lock.try_lock()).is_ok() {
                    break;
                }
                // Someone who brings something back is done in a moment.
                let wait = asked || held(&dir, UNDO_ASKS);
                ensure!(wait && from.elapsed() < UNDO_WAITS, WRITING);
            }
            if stands(&dir, RUN, &run) && stands(&dir, LOCK, &lock) {
                return Self::begin(dir, lock, Part::Run { _run: run, undo });
            }
        }
    }
    /// Open the journal to bring something back. A run makes way for this, and
    /// goes on once it's over.
    pub fn open_to_undo(dir: PathBuf) -> Result<Self> {
        let from = Instant::now();
        loop {
            prepare(&dir)?;
            let (lock, undo) = (private(&dir.join(LOCK))?, private(&dir.join(UNDO_ASKS))?);
            let left = || UNDO_WAITS.saturating_sub(from.elapsed());
            // Another undo goes first.
            ensure!(within(left(), || undo.try_lock())?, WRITING);
            while !within(OTHERS_WAIT.min(left()), || lock.try_lock())? {
                ensure!(held(&dir, RUN) && !left().is_zero(), WRITING);
            }
            if stands(&dir, UNDO_ASKS, &undo) && stands(&dir, LOCK, &lock) {
                return Self::begin(dir, lock, Part::Undo { _undo: undo });
            }
        }
    }
    fn begin(dir: PathBuf, lock: Lock, part: Part) -> Result<Self> {
        let mut journal = Self {
            data: read(&dir)?,
            seen: version(&dir),
            at: None,
            broken: None,
            dir,
            lock,
            part,
        };
        journal.receive()?;
        Ok(journal)
    }
    /// Do something that only reads. Someone may bring a worktree back
    /// meanwhile, so everything that `work` saw can be out of date. This fails
    /// when it was the worktree that the caller works on.
    ///
    /// Whatever changed in `data` has to be saved before, because this may read
    /// it again.
    ///
    /// This is the only place that lets go of the lock. When it can't get that
    /// back, or can't read the journal, this and everything after it fails.
    pub fn apart<T>(&mut self, work: impl FnOnce(&State) -> T) -> Result<T> {
        self.usable()?;
        debug_assert!(self.saved(), "a change wasn't saved before letting go");
        let Part::Run { undo, .. } = &self.part else {
            return Ok(work(&self.data));
        };
        self.broken = Some(LOST);
        self.lock.unlock().context(LOST)?;
        let result = work(&self.data);
        // One that waits or is at work goes first.
        let locked = undo.lock_shared().and_then(|()| self.lock.lock());
        // Others can go on even when this one can't.
        let let_go = undo.unlock();
        locked.and(let_go).context(LOST)?;
        self.catch_up()?;
        Ok(result)
    }
    /// Let someone who waits bring a worktree back now. As with `apart`,
    /// everything has to be saved, and this fails when it was the worktree that
    /// the caller works on.
    pub fn make_way(&mut self) -> Result<()> {
        self.usable()?;
        // Between two files of one worktree, this would take too long.
        debug_assert!(self.at.is_some() || self.saved(), "a change wasn't saved");
        if let Part::Run { undo, .. } = &self.part {
            match undo.try_lock_shared() {
                Ok(()) => undo.unlock()?,
                Err(TryLockError::WouldBlock) => return self.apart(|_| ()),
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        Ok(())
    }
    /// Work on one receipt at a time. `apart` and `make_way` fail inside `work`
    /// once someone brought that one back.
    pub fn on<T>(
        &mut self,
        at: Option<usize>,
        work: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let before = std::mem::replace(&mut self.at, at);
        let result = work(self);
        self.at = before;
        result
    }
    /// Read what an undo wrote, now that the lock is back. Nothing else can come
    /// in between, except for an earlier Botmop, which doesn't know that a run
    /// goes on.
    fn catch_up(&mut self) -> Result<()> {
        if !stands(&self.dir, LOCK, &self.lock) {
            self.broken = Some("Botmop's records were deleted meanwhile");
            return self.usable();
        }
        let now = version(&self.dir);
        if now == self.seen {
            self.broken = None;
            // The files of one that was back already don't change the journal.
            self.say_back();
            return Ok(());
        }
        let new = read(&self.dir).context(LOST)?;
        let fixed = |s: &State| {
            let ids: Vec<_> = s.receipts.iter().map(|r| &r.id).collect();
            serde_json::to_vec(&(s.paused, &s.rules, &s.auto, ids))
        };
        if fixed(&new)? != fixed(&self.data)? {
            self.broken = Some("The settings changed meanwhile, so the next run goes on");
            return self.usable();
        }
        let old = std::mem::replace(&mut self.data, new);
        self.seen = now;
        self.broken = None;
        self.say_back();
        // Whoever brought it back may have been stopped halfway. Then the
        // receipt or a pin says so, and so does the place itself.
        let Some(mine) = self.at.map(|i| &self.data.receipts[i]) else {
            return Ok(());
        };
        let pinned = |s: &State| s.pins.contains(&mine.tree.id());
        let kept = mine.output.is_none() && !pinned(&old) && pinned(&self.data);
        let wanted = mine.wanted || kept;
        let back = mine.phase != Phase::Intent && mine.in_place();
        ensure!(mine.pending() && !wanted && !back, BROUGHT_BACK);
        Ok(())
    }
    /// Show which worktrees are back in their place, with all of their files.
    fn say_back(&self) {
        progress::back(|tree| {
            let mut all = self.data.receipts.iter().rev();
            let last = all.find(|r| r.output.is_none() && r.tree.admin_id == tree.admin_id);
            last.is_some_and(|r| r.phase == Phase::Restored && !copies::unfinished(&self.dir, r))
        });
    }
    /// Whether this may still write. Without that, nothing may move either.
    pub fn usable(&self) -> Result<()> {
        self.broken.map_or(Ok(()), |why| bail!(why))
    }
    /// Save what changed in memory, if anything did.
    pub fn settle(&mut self) -> Result<()> {
        self.usable()?;
        if self.saved() { Ok(()) } else { self.save() }
    }
    /// Whether the journal has everything that is in memory.
    fn saved(&self) -> bool {
        let same =
            |a: &State, b: &State| serde_json::to_value(a).ok() == serde_json::to_value(b).ok();
        read(&self.dir).is_ok_and(|saved| same(&saved, &self.data))
    }
    /// Take in sessions that started or ended since the last look.
    pub fn receive(&mut self) -> Result<()> {
        self.usable()?;
        let log = events(&self.dir)?;
        if self.data.replay(&log)? {
            self.save()?;
            log.set_len(0)?;
        }
        Ok(())
    }
    /// Turn automatic cleanup on, change it or take it away. An earlier Botmop
    /// can't open the journal while it's on, so it can't leave a part out.
    pub fn set_auto(&mut self, auto: Option<Auto>) -> Result<()> {
        if self.data.auto.is_none() && auto.is_some() {
            // Nobody asked to turn off this one.
            self.off_done()?;
        }
        self.data.version = if auto.is_some() { 3 } else { 2 };
        self.data.auto = auto;
        self.save()
    }
    pub fn save(&mut self) -> Result<()> {
        self.usable()?;
        validate(&self.dir)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer(&mut file, &self.data)?;
        file.flush()?;
        ensure!(
            file.as_file().metadata()?.len() < 64 * 1024 * 1024,
            "journal limit reached"
        );
        file.as_file().sync_all()?;
        file.persist(self.dir.join(JOURNAL))?;
        self.seen = version(&self.dir);
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
    /// Keep a private copy of someone else's file.
    pub fn keep_text(&self, name: &str, text: &str) -> Result<()> {
        self.usable()?;
        // Only the owner can read a temporary file, and renaming keeps that.
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(self.dir.join(name))?;
        Ok(())
    }
    /// Let the file that is there now take the place of that copy. On another
    /// disk it can't, and the copy stays.
    pub fn keep_file(&self, name: &str, file: tempfile::NamedTempFile) {
        let private = fs::Permissions::from_mode(0o600);
        if fs::set_permissions(file.path(), private).is_ok() {
            file.persist(self.dir.join(name)).ok();
        }
    }
    /// Delete everything Botmop keeps, and return what it didn't put there.
    /// The journal goes last, so a failure on the way loses no history.
    pub fn erase(self) -> Result<Vec<PathBuf>> {
        self.usable()?;
        ensure!(
            !self.data.receipts.iter().any(Receipt::pending),
            "folders are still set aside"
        );
        ensure!(
            !self
                .data
                .receipts
                .iter()
                .any(|r| copies::unfinished(&self.dir, r)),
            "local files aren't back yet"
        );
        validate(&self.dir)?;
        for id in copies::ids(&self.dir)? {
            copies::remove(&self.dir, &id)?;
        }
        let mut left = vec![];
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if FILES.contains(&&*name) || job::keeps(&name) {
                disk::unlink(&entry.path())?;
            } else if name == "copies" {
                // Fails when something else is in it.
                if disk::unlink_folder(&entry.path()).is_err() {
                    left.push(entry.path());
                }
            } else if ![LOCK, RUN, UNDO_ASKS, JOURNAL].contains(&&*name) {
                left.push(entry.path());
            }
        }
        let journal = self.dir.join(JOURNAL);
        if !disk::vacant(&journal) {
            disk::unlink(&journal)?;
        }
        if left.is_empty() {
            // The one that every version goes by is the last.
            for name in [UNDO_ASKS, RUN, LOCK] {
                disk::unlink(&self.dir.join(name))?;
            }
            disk::unlink_folder(&self.dir)?;
        }
        Ok(left)
    }
    pub fn stage(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }
    pub fn new_id(&self) -> String {
        format!("R{:06}", self.data.receipts.len() + 1)
    }
    pub fn intent(&mut self, mut r: Receipt) -> Result<usize> {
        r.version = Some(VERSION.into());
        ensure!(
            disk::vacant(&self.stage(&r.id)),
            "staging destination occupied"
        );
        let i = self.data.receipts.len();
        // Version 1 only supported retirements with a rule and a PR.
        if r.retirement
            .as_ref()
            .is_some_and(|ret| matches!(ret.evidence, Evidence::Integrated { .. }))
        {
            self.data.version = self.data.version.max(2);
        }
        self.data.receipts.push(r);
        self.at = Some(i);
        self.save()?;
        Ok(i)
    }
    pub fn mark(&mut self, i: usize, phase: Phase, now: u64) -> Result<()> {
        let r = &mut self.data.receipts[i];
        r.known()?;
        r.version = Some(VERSION.into());
        r.phase = phase;
        r.changed = now;
        r.wanted &= r.pending();
        self.save()
    }
}
