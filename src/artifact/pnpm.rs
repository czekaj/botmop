//! pnpm keeps each package once, in the workspace's `node_modules/.pnpm`, and
//! the `node_modules` of every project holds only links to them and the
//! commands they bring. `.modules.yaml` records the install, and a copy of
//! the lockfile it installed sits beside the packages.
//!
//! An install passes when every package its projects use is one that both
//! lockfiles list with the same download, every link leads to such a package
//! or to a project of the workspace, every command runs a file its package
//! names, and nothing was written after the install ended. Each file of a
//! package also has to be one that pnpm's store lists for it, as far as the
//! store still can say. A look at many worktrees goes by its size and date, and
//! reads it where those say nothing. Before anything goes, Botmop compares what
//! every file holds. It reads pnpm's files and never runs pnpm.
//!
//! pnpm leaves the packages of earlier installs beside the ones it needs,
//! and deletes them itself about a week later. Neither lockfile lists one,
//! and only another package leads to it. Those go with the install.
//!
//! pnpm can also keep every package in one store that several checkouts
//! share, such as one in the main checkout. Then the install holds only
//! links into that store, and only the links go when it is cleaned.
//!
//! Where a disk can't copy a file without using more space, as on most Linux
//! computers, pnpm gives each file of its store another name in the install.
//! Only that name goes when the install is cleaned, and the store keeps the
//! file.
use super::{CHANGED, caches, edited, hex, json, leftover, npm, sample, typescript};
use crate::{
    disk::{self, Entry, Manifest},
    git::Tree,
    progress,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256, Sha512};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::Metadata,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Component, Path, PathBuf},
    sync::Mutex,
};

mod index;
mod record;
use index::{Contents, Listing, Store};

/// A record that is missing parts, or that a pnpm Botmop doesn't know wrote.
const UNREADABLE: &str = "old_install_record";
/// A store outside the install that the record doesn't name plainly, or a
/// package in it that can't be read.
const SHARED: &str = "shared_store";
/// What to say when the store couldn't answer for every file. It may be gone,
/// or from another version of pnpm, or pnpm may have tidied it up.
pub(crate) const UNSURE: &str =
    "pnpm's store couldn't confirm every file. Reinstalling may need downloads.";
/// What to say about an install whose files are the store's own.
const STORED: &str = "Frees little, because its files stay in pnpm's store.";
/// The most a lockfile may hold. A large workspace's is a few megabytes.
const LOCKFILE: u64 = 64 * 1024 * 1024;
/// The most a command that pnpm changed may hold.
const SCRIPT: u64 = 64 * 1024 * 1024;
/// The folder where pnpm records the scripts it ran across the workspace.
const TASK_RUNS: &str = ".pnpm-task-run-state-v1";
/// The most a record of one run may hold. Each script it ran takes a line.
const TASK_RUN: u64 = 1024 * 1024;
/// The folder where `pnpm patch` puts a package for someone to edit.
const PATCHES: &str = ".pnpm_patches";
/// Someone's edits are in there, and no patch has them.
pub(crate) const UNSAVED: &str = "pnpm_patch";
/// A package isn't as the store lists it, and it may not have been a person who
/// changed it. Or it's from a version of pnpm that Botmop can't check.
pub(crate) const UNCONFIRMED: &str = "unconfirmed_packages";
const MILLISECOND: i128 = 1_000_000;

/// When the install in this `node_modules` ended. pnpm writes its record and the
/// copy of the lockfile then, and nothing else after them.
pub(super) fn end(modules: &Path) -> Result<disk::Time> {
    let written = |file| modules.join(file).symlink_metadata();
    let end = disk::written(&written(".modules.yaml")?);
    Ok(end.max(disk::written(&written(".pnpm/lock.yaml")?)))
}
/// The store that an install took its packages from, also when a link leads
/// there. Nothing when the record doesn't name one that is there.
fn home(record: &Value) -> PathBuf {
    let store = Path::new(record["storeDir"].as_str().unwrap_or_default());
    let store = Some(store).filter(|p| p.is_absolute());
    store
        .and_then(|p| p.canonicalize().ok())
        .unwrap_or_default()
}

/// What pnpm's store says about a file in a package.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Answer {
    /// It is as pnpm left it. If its date can't show that, `settle` still looks
    /// at its contents.
    Fine,
    /// The store has no list of the package.
    Open,
    /// It isn't as the store lists it. The package's own scripts, a patch or an
    /// earlier pnpm can be why, or somebody changed it.
    Doubt,
    /// Somebody changed or added it.
    Changed,
}
/// What the store says about the packages of an install that aren't fine.
#[derive(Default)]
pub(super) struct Edits<'a> {
    pub changed: BTreeSet<&'a str>,
    /// The store can't tell for these.
    pub open: BTreeSet<&'a str>,
    /// Some files went by their dates alone.
    pub unread: bool,
}
/// Whether an install's files are as pnpm left them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Files {
    Fine,
    /// As far as their dates say. Nobody read them.
    Unread,
    /// The store can't confirm all of them.
    Open,
}
/// What `settle` found out.
#[derive(Default)]
struct Settled {
    /// The packages with a file that isn't as pnpm left it.
    other: Vec<(PathBuf, Answer)>,
    /// It left out files that only reading them can settle.
    unread: bool,
}
/// Where pnpm put each package itself, with `nodeLinker: hoisted`.
pub(super) struct Hoisted {
    home: PathBuf,
    installed: Lockfile,
    /// The package in each folder, from the project with the lockfile.
    places: BTreeMap<PathBuf, String>,
}
impl Hoisted {
    pub(super) fn read(project: &Path) -> Result<Self> {
        let modules = project.join("node_modules");
        let record = record::read(&modules)?;
        let places = record["hoistedLocations"].as_object();
        let mut all = BTreeMap::new();
        for (package, places) in places.context(UNREADABLE)? {
            // Such as `vue@3.5.22(typescript@5.9.2)`.
            let id = package.split('(').next().unwrap_or(package);
            for place in places.as_array().context(UNREADABLE)? {
                all.insert(place.as_str().context(UNREADABLE)?.into(), id.into());
            }
        }
        Ok(Self {
            home: home(&record),
            installed: Lockfile::read(&modules.join(".pnpm/lock.yaml"))?,
            places: all,
        })
    }
    /// Whether pnpm put a package in this folder.
    pub(super) fn has(&self, folder: &Path) -> bool {
        self.places.contains_key(folder)
    }
    /// The packages with a file that isn't as pnpm left it. `around` is the
    /// folder with this `node_modules`, from the project with the lockfile.
    pub(super) fn edits<'a>(
        self,
        t: &Tree,
        project: &Path,
        around: &Path,
        packages: &'a Map<String, Value>,
        found: &[Entry],
        reading: bool,
    ) -> Result<Edits<'a>> {
        let Self {
            home,
            installed,
            places,
        } = self;
        let mut store = Packages::new(t, PathBuf::new(), None, Lockfile::default(), installed);
        store.reading = reading;
        let (mut names, mut answers) = (BTreeMap::new(), BTreeMap::new());
        let mut note = |name, answer: Answer| {
            let worst = answers.entry(name).or_insert(answer);
            *worst = answer.max(*worst);
        };
        let root = project.join(around);
        for (name, e) in npm::packaged(packages, found) {
            let package = Package {
                at: root.join(name),
                id: places[&around.join(name)].clone(),
                listed: true,
            };
            names.insert(package.at.clone(), name);
            let place = root.join("node_modules").join(&e.relative);
            note(name, store.compare(&home, &package, &place, e));
        }
        let settled = store.settle()?;
        for (package, answer) in settled.other {
            note(names[&package], answer);
        }
        let mut edits = Edits {
            unread: settled.unread,
            ..Edits::default()
        };
        for (name, answer) in answers {
            match answer {
                Answer::Fine => continue,
                Answer::Open | Answer::Doubt => edits.open.insert(name),
                Answer::Changed => edits.changed.insert(name),
            };
        }
        Ok(edits)
    }
}

/// The pnpm install that a `node_modules` folder belongs to.
pub(super) struct Install {
    /// The project with the lockfile, whose `node_modules` holds the packages.
    workspace: PathBuf,
}
impl Install {
    /// The install a project's `node_modules` belongs to: its own, or the one
    /// of the workspace around it. npm's install is never one.
    pub(super) fn find(t: &Tree, pkg: &Path, root: &Path) -> Option<Self> {
        if !disk::vacant(&root.join(".package-lock.json")) {
            return None;
        }
        let recorded = |dir: &Path| {
            let record = dir.join("node_modules/.modules.yaml").symlink_metadata();
            record.is_ok_and(|m| m.is_file())
        };
        let mut above = pkg.ancestors().take_while(|p| p.starts_with(&t.path));
        let workspace = above.find(|p| recorded(p))?;
        Some(Self {
            workspace: workspace.into(),
        })
    }
    fn modules(&self) -> PathBuf {
        self.workspace.join("node_modules")
    }
    /// Whether an entry whose name means local data elsewhere is pnpm's or a
    /// package's own. A store kept inside the install has its index, and
    /// sorts files into folders by the first two characters of their hash,
    /// such as `db`. A package names its folders as it likes, such as
    /// `dist/db` for its database code. The check still reads every file in
    /// them.
    pub(super) fn keeps(&self, root: &Path, e: &Entry) -> bool {
        let named = |name: &str| e.directory && !name.starts_with('.');
        root == self.modules()
            && match parts(&e.relative)[..] {
                [
                    ".pnpm-store",
                    v,
                    "index.db" | "index.db-wal" | "index.db-shm",
                ] => numbered(v) && !e.directory,
                [".pnpm-store", v, "files", dir] => numbered(v) && e.directory && hex(dir, 2),
                [".pnpm-store", v, "links", .., name] => numbered(v) && named(name),
                [".pnpm", dir, "node_modules", .., name] => dir != "node_modules" && named(name),
                [PATCHES, _, .., name] => named(name),
                _ => false,
            }
    }
    /// What pnpm recorded, with the lockfile the packages have to match, the
    /// store it took them from, under its own name also when a link leads
    /// there, and when the install ended.
    fn read<'a>(
        &self,
        t: &'a Tree,
        lockfile: &Path,
    ) -> Result<(Packages<'a>, PathBuf, disk::Time)> {
        let modules = self.modules();
        let record = record::read(&modules)?;
        ensure!(record::names_store(&record), UNREADABLE);
        let store = record["virtualStoreDir"].as_str().map(Path::new);
        let store = store.context(UNREADABLE)?;
        ensure!(
            record["layoutVersion"] == 5 && record["nodeLinker"] == "isolated",
            UNREADABLE
        );
        let local = store == Path::new(".pnpm") || store == modules.join(".pnpm");
        let links = if local {
            None
        } else {
            Some(shared_store(&record, &modules, store).context(SHARED)?)
        };
        let expected = Lockfile::read(lockfile)?;
        let installed = Lockfile::read(&modules.join(".pnpm/lock.yaml"))?;
        let mut packages = Packages::new(t, modules.join(".pnpm"), links, expected, installed);
        packages.strict = record::known(&record);
        Ok((packages, home(&record), end(&modules)?))
    }
    /// Whether a package in this `node_modules` has a file that the store
    /// can't confirm: one it doesn't list, one with other contents or one it
    /// has no answer for. It may be somebody's own. A worktree that a
    /// person removes takes the install along whatever is in it, so nothing
    /// else counts here, nor whether the project asks for the same packages.
    pub(super) fn confirm(
        t: &Tree,
        modules: &Path,
        found: &[Entry],
        reading: bool,
    ) -> Result<Files> {
        let install = Self {
            workspace: modules.parent().context(UNREADABLE)?.into(),
        };
        let (mut packages, home, _) = install.read(t, &modules.join(".pnpm/lock.yaml"))?;
        packages.reading = reading;
        for e in found.iter().filter(|e| !e.directory) {
            let (package, store) = match parts(&e.relative)[..] {
                [".pnpm", dir, "node_modules", ..] if dir != "node_modules" => {
                    let folder = packages.store.join(dir);
                    (packages.package(&folder)?, home.clone())
                }
                [".pnpm-store", version, "links", ref below @ ..] if numbered(version) => {
                    let store = modules.join(".pnpm-store").join(version);
                    let (package, full, version) =
                        linked(&store.join("links"), below).context("unknown_package")?;
                    (packages.unpacked(&package, &full, version)?, store)
                }
                _ => continue,
            };
            let place = modules.join(&e.relative);
            // A package's scripts can leave files beside it.
            let Ok(below) = place.strip_prefix(&package.at) else {
                continue;
            };
            if npm::linked(e, below) {
                continue;
            }
            if packages.compare(&store, &package, &place, e) != Answer::Fine {
                return Ok(Files::Open);
            }
        }
        let settled = packages.settle()?;
        Ok(match settled.other.is_empty() {
            false => Files::Open,
            true if settled.unread => Files::Unread,
            true => Files::Fine,
        })
    }
    pub(super) fn check(
        &self,
        t: &Tree,
        pkg: &Path,
        root: &Path,
        meta: &Value,
        m: &Manifest,
        reading: bool,
    ) -> Result<Option<&'static str>> {
        let modules = self.modules();
        let lockfile = self.workspace.join("pnpm-lock.yaml");
        t.tracked(&lockfile)
            .ok()
            .context("missing_install_record")?;
        let own = pkg == self.workspace;
        if !own {
            let listed = t.tracked(&self.workspace.join("pnpm-workspace.yaml"));
            listed.ok().context("missing_install_record")?;
        }
        let (mut packages, home, end) = self.read(t, &lockfile)?;
        packages.reading = reading;
        // A store in the install goes with it, so it keeps none of the files.
        let files = home.join("files").canonicalize();
        let keeps = home.is_absolute() && files.is_ok_and(|files| !files.starts_with(&modules));
        // The files that the store has as well, by their volume and number.
        let mut stored = BTreeSet::new();
        // What `pnpm patch` put there, by the package it is for.
        let mut patches: BTreeMap<_, Vec<_>> = BTreeMap::new();
        // The worst of the answers so far.
        let mut worst = Answer::Fine;
        // The project's own part of both lockfiles.
        let below = pkg.strip_prefix(&self.workspace)?;
        let importer = if own {
            "."
        } else {
            below.to_str().context(UNREADABLE)?
        };
        ensure!(
            packages.expected.importers.contains(importer)
                && packages.installed.importers.contains(importer),
            "lock_mismatch"
        );
        let caches = caches(t, pkg, root, meta, m)?;
        for e in m.entries.iter().skip(1) {
            let cached = || caches.iter().any(|dir| e.relative.starts_with(dir));
            if e.directory || !sample(e) && cached() {
                continue;
            }
            let place = root.join(&e.relative);
            ensure!(
                !sample(e) || own && packages.holds(&modules, &place),
                "sensitive_file"
            );
            if e.link.is_some() && disk::shortcut(&e.relative) {
                continue;
            }
            if let Some(to) = &e.link {
                // Packages come without links, so nobody saved this one.
                ensure!(!own || !e.relative.starts_with(PATCHES), UNSAVED);
                let to = land(place.parent().context("unsafe_entry")?, to);
                let to = to.context("unsafe_entry")?;
                // In a store kept inside the install, packages link to the
                // ones they need there.
                if let [".pnpm-store", v, "links", ..] = parts(&e.relative)[..]
                    && own
                    && numbered(v)
                {
                    let links = modules.join(".pnpm-store").join(v).join("links");
                    packages.linked(&links, &to, true)?;
                    continue;
                }
                let to = packages.folder(&to, true)?;
                // A package from an earlier install still leads to the ones
                // it used. A project never does once pnpm is done.
                let package = matches!(parts(&e.relative)[..],
                    [".pnpm", dir, "node_modules", ..] if own && dir != "node_modules");
                ensure!(to.listed || package, "lock_mismatch");
                continue;
            }
            if typescript(root, e) || leftover(t, pkg, root, meta, e)? {
                continue;
            }
            // The package that a file is in, and the store that lists it.
            let mut inside = None;
            // Whether the file belongs here, and if so whether pnpm wrote it
            // before the install ended.
            let known = match parts(&e.relative).as_slice() {
                [".bin", command] => Some(packages.command(&home, &place, command)?),
                _ if !own => None,
                [".modules.yaml"] | [".pnpm", "lock.yaml"] => Some(true),
                // pnpm notes here each time it finds the install up to date,
                // as before it runs a script.
                [".pnpm-workspace-state-v1.json"] => {
                    let state = json(&place).ok().context(UNREADABLE)?;
                    ensure!(state["lastValidatedTimestamp"].is_number(), UNREADABLE);
                    Some(false)
                }
                // Up to version 10.12.
                [".pnpm-workspace-state.json"] => anyhow::bail!(UNCONFIRMED),
                // pnpm records here the scripts it runs across the workspace,
                // so that a run that stopped can carry on.
                [TASK_RUNS, name] => {
                    task_run(&place, name).context("unknown_package")?;
                    Some(false)
                }
                // pnpm leaves these in place once someone saved the patch.
                [PATCHES, "state.json"] => {
                    let state = json(&place).ok().context("unknown_package")?;
                    ensure!(state.is_object(), "unknown_package");
                    Some(false)
                }
                [PATCHES, ..] => {
                    let mut above = e.relative.ancestors().skip(1);
                    let of = |p: &Path| crate::copies::patch(&Path::new("node_modules").join(p));
                    let package = above.find_map(|p| Some((p, of(p)?)));
                    let (folder, package) = package.context("unknown_package")?;
                    let files = patches.entry((folder, package)).or_default();
                    // Finder leaves these by itself, and a patch has none.
                    files.extend((!finders(&e.relative)).then_some(e));
                    Some(false)
                }
                [".pnpm", "node_modules", ".bin", command] => {
                    Some(packages.command(&home, &place, command)?)
                }
                [".pnpm", dir, "node_modules", ..] if *dir != "node_modules" => {
                    let folder = packages.store.join(dir);
                    let package = packages.package(&folder)?;
                    let known = place.starts_with(&package.at);
                    inside = Some((package, home.clone()));
                    known.then_some(true)
                }
                // A store that pnpm keeps inside the install when it can't
                // use the one in the home folder, as for an agent that can't
                // write there. A later install can use another store and
                // leave this one behind.
                [".pnpm-store", version, below @ ..] if numbered(version) => {
                    let store = modules.join(".pnpm-store").join(version);
                    let (timed, package) = store_file(&mut packages, &store, below)?;
                    inside = package.map(|package| (package, store));
                    Some(timed)
                }
                _ => None,
            };
            let timed = known.context("unknown_package")?;
            ensure!(!timed || e.mtime <= end, "later_writes");
            if let Some((package, store)) = inside {
                worst = packages.compare(&store, &package, &place, e).max(worst);
                ensure!(worst != Answer::Changed, CHANGED);
                let keeps = keeps && store == home;
                if e.outside && keeps && packages.stored(&store, &package, &place, e) {
                    stored.insert((e.identity.dev, e.identity.ino));
                }
            }
        }
        let kept = match patches.is_empty() {
            true => BTreeSet::new(),
            false => kept(t)?,
        };
        for ((folder, package), files) in patches {
            let saved = packages.saved(&home, &package, folder, root, &files, &kept)?;
            ensure!(saved, UNSAVED);
        }
        for (_, answer) in packages.settle()?.other {
            worst = answer.max(worst);
        }
        ensure!(worst != Answer::Changed, CHANGED);
        // Nobody is there to say whose work it is.
        ensure!(worst != Answer::Doubt, UNCONFIRMED);
        ensure!(worst != Answer::Open || !packages.strict, UNCONFIRMED);
        // Any other file with a name elsewhere, wherever it is in the install.
        // A package's script can give one of the store's files another name,
        // as esbuild's does with its program.
        for e in m.entries.iter().filter(|e| e.outside) {
            let package = matches!(parts(&e.relative)[..], [".pnpm" | ".pnpm-store", _, _, ..]);
            ensure!(
                stored.contains(&(e.identity.dev, e.identity.ino)),
                if package { SHARED } else { "unsafe_entry" }
            );
        }
        Ok(match worst {
            Answer::Fine => (!stored.is_empty()).then_some(STORED),
            _ => Some(UNSURE),
        })
    }
}

/// The hashes of the patches that Git tracks here, as pnpm's lockfile names them:
/// of the text, with the line endings of Unix.
fn kept(t: &Tree) -> Result<BTreeSet<String>> {
    let mut files = t.files(&t.path)?;
    files.retain(|file| file.extension().is_some_and(|kind| kind == "patch"));
    let hash = |file: PathBuf| {
        let mut text = disk::read(&t.path.join(file), LOCKFILE).ok()?;
        let mut last = 0;
        let windows = |i: usize, text: &[u8]| text[i] == b'\r' && text.get(i + 1) == Some(&b'\n');
        for i in 0..text.len() {
            if !windows(i, &text) {
                text[last] = text[i];
                last += 1;
            }
        }
        text.truncate(last);
        Some(crate::hex(&Sha256::digest(&text)))
    };
    Ok(files.into_iter().filter_map(hash).collect())
}
/// A file that Finder leaves in each folder it shows.
fn finders(rel: &Path) -> bool {
    rel.ends_with(".DS_Store")
}
/// A store's folder for one version of its layout, such as `v11`.
fn numbered(name: &str) -> bool {
    name.strip_prefix('v')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
/// The folder of a store outside the install that holds the packages pnpm
/// links to, when they share one store. The record names it twice: as the
/// store, and as the folder of packages in it, from where the install is.
fn shared_store(record: &Value, modules: &Path, packages: &Path) -> Option<PathBuf> {
    let store = Path::new(record["storeDir"].as_str()?);
    let version = store.file_name()?.to_str()?;
    let links = if packages.is_absolute() {
        Some(packages.to_owned()).filter(|p| disk::valid_path(p))
    } else {
        land(modules, packages)
    }?;
    let named = store.is_absolute() && links == store.join("links");
    (named && numbered(version) && !links.starts_with(modules)).then_some(links)
}
/// A file of the store: one named by the hash of its contents, a package
/// that pnpm unpacked from them, or the index of both. A store keeps every
/// package it ever got. One that other checkouts link into also notes where
/// they are, and that note keeps it. Returns whether the install's time
/// applies to the file, and the package it is in.
fn store_file(
    packages: &mut Packages,
    store: &Path,
    inside: &[&str],
) -> Result<(bool, Option<Package>)> {
    let content = |name: &str| hex(name.strip_suffix("-exec").unwrap_or(name), 126);
    match inside {
        // The index is a database that pnpm updates as it closes.
        ["index.db" | "index.db-wal" | "index.db-shm"] => Ok((false, None)),
        ["files", dir, name] if hex(dir, 2) && content(name) => Ok((true, None)),
        ["links", rest @ ..] => {
            let (package, full, version) =
                linked(&store.join("links"), rest).context("unknown_package")?;
            let package = packages.unpacked(&package, &full, version)?;
            Ok((true, Some(package)))
        }
        _ => anyhow::bail!("unknown_package"),
    }
}
/// The package that a path in a store's `links` is in, as in
/// `@/vue/3.5.22/<hash>/node_modules/vue` or `@vue/shared/...` for a scoped
/// one, with its name and version.
fn linked<'a>(links: &Path, parts: &[&'a str]) -> Option<(PathBuf, String, &'a str)> {
    let [scope, name, version, hash, "node_modules", rest @ ..] = parts else {
        return None;
    };
    let full = match *scope {
        "@" => name.to_string(),
        _ if scope.starts_with('@') && scope.len() > 1 => format!("{scope}/{name}"),
        _ => return None,
    };
    let inside = rest.iter().collect::<PathBuf>().starts_with(&full);
    let folder = [*scope, *name, *version, *hash, "node_modules"];
    let folder = folder.iter().fold(links.to_owned(), |p, part| p.join(part));
    (hex(hash, 64) && inside).then(|| (folder.join(&full), full, *version))
}
/// A file in pnpm's record of the scripts it ran across the workspace. It
/// notes the last run, and for each run, its scripts that finished, or
/// that it finished or stopped, in empty files beside them.
fn task_run(place: &Path, name: &str) -> Option<()> {
    let invocation = |v: &Value| v["invocation"].as_str().is_some_and(|s| hex(s, 64));
    let run = |v: &Value| v["run"].as_str().is_some_and(run_id);
    if name == "latest.json" {
        let latest = json(place).ok()?;
        return (latest["version"] == 1 && invocation(&latest) && run(&latest)).then_some(());
    }
    let (stem, ending) = name.rsplit_once('.')?;
    let (id, number) = stem.split_once('.')?;
    if !hex(id, 64) || !run_id(number) {
        return None;
    }
    match ending {
        "finished" | "published" => (place.symlink_metadata().ok()?.len() == 0).then_some(()),
        "jsonl" => {
            let text = String::from_utf8(disk::read(place, TASK_RUN).ok()?).ok()?;
            let mut lines = text.lines().map(serde_json::from_str::<Value>);
            let head = lines.next()?.ok()?;
            let ours = |v: &Value| v["run"] == number;
            let header = head["version"] == 1 && head["invocation"] == id && ours(&head);
            let tasks = lines.all(|line| {
                line.is_ok_and(|v| ours(&v) && v["project"].is_string() && v["task"].is_string())
            });
            (header && tasks).then_some(())
        }
        _ => None,
    }
}
/// A run as pnpm numbers it: when it started, in hexadecimal milliseconds,
/// the process, and a count, as in `01a29b0d9480-16-1`.
fn run_id(s: &str) -> bool {
    let mut parts = s.split('-');
    let digits = |p: Option<&str>| {
        p.is_some_and(|p| !p.is_empty() && p.len() <= 20 && p.bytes().all(|b| b.is_ascii_digit()))
    };
    let time = parts
        .next()
        .is_some_and(|p| (1..=16).contains(&p.len()) && hex(p, p.len()));
    time && digits(parts.next()) && digits(parts.next()) && parts.next().is_none()
}

fn parts(rel: &Path) -> Vec<&str> {
    rel.iter().filter_map(|s| s.to_str()).collect()
}

/// Where a relative link in `dir` points, worked out without following
/// anything. A link that names a whole path has no answer.
pub(super) fn land(dir: &Path, to: &Path) -> Option<PathBuf> {
    let mut path = dir.to_owned();
    for part in to.components() {
        match part {
            Component::Normal(name) => path.push(name),
            Component::ParentDir if path.pop() => {}
            Component::CurDir => {}
            _ => return None,
        }
    }
    disk::valid_path(&path).then_some(path)
}

/// The name of the package that a folder of the store holds, which its
/// own name starts with, as in `@scope+name@1.0.0`, and what follows it.
fn named(dir: &str) -> Option<(String, &str)> {
    match dir.strip_prefix('@') {
        Some(scoped) => {
            let (scope, rest) = scoped.split_once('+')?;
            let (name, rest) = rest.split_once('@')?;
            Some((format!("@{scope}/{name}"), rest))
        }
        None => dir.split_once('@').map(|(name, rest)| (name.into(), rest)),
    }
}

/// A package folder, and whether the install uses it.
#[derive(Clone)]
struct Package {
    at: PathBuf,
    /// Its name and version, as in `vue@3.5.22`. A project has none.
    id: String,
    /// Both lockfiles list it with the same download. Neither lists one that
    /// an earlier install left.
    listed: bool,
}

/// A file with the size that the store lists, for `settle` to read.
struct Doubt {
    place: PathBuf,
    size: u64,
    /// Its date, in nanoseconds.
    at: i128,
    /// The hash of its contents if it's fine is one of these.
    hashes: Vec<String>,
    /// What to say when it isn't.
    otherwise: Answer,
}
/// Those of one package.
#[derive(Default)]
struct Doubts {
    files: Vec<Doubt>,
    /// Others of its files have their dates from the store, so nobody read those.
    apart: bool,
}

/// What both lockfiles say, and what has been found to match them.
struct Packages<'a> {
    t: &'a Tree,
    /// The workspace's `node_modules/.pnpm`.
    store: PathBuf,
    /// The packages of a store that checkouts share, when the install's are
    /// there.
    links: Option<PathBuf>,
    /// The lockfile Git tracks.
    expected: Lockfile,
    /// The one pnpm installed from.
    installed: Lockfile,
    /// Each folder of the store, with the package in it, or why not.
    folders: BTreeMap<PathBuf, Result<Package, String>>,
    /// Each folder a link leads to that may be a project of the workspace.
    projects: BTreeMap<PathBuf, bool>,
    /// The index of each store that lists some of the packages.
    indexes: BTreeMap<PathBuf, Option<Store>>,
    /// What the store lists for each package, by the package's folder.
    listings: BTreeMap<PathBuf, Option<Listing>>,
    /// The files to `settle`, by the package's folder.
    doubts: BTreeMap<PathBuf, Doubts>,
    /// Whether to read every file, also where its date says enough for a quick
    /// look.
    reading: bool,
    /// Whether the store has to list every package. Without a list, a file goes by
    /// its date, and an edit that another install followed looks like pnpm's. Botmop
    /// never took an install with a record in YAML that way.
    strict: bool,
}
impl<'a> Packages<'a> {
    fn new(
        t: &'a Tree,
        store: PathBuf,
        links: Option<PathBuf>,
        expected: Lockfile,
        installed: Lockfile,
    ) -> Self {
        Self {
            t,
            store,
            links,
            expected,
            installed,
            folders: BTreeMap::new(),
            projects: BTreeMap::new(),
            indexes: BTreeMap::new(),
            listings: BTreeMap::new(),
            doubts: BTreeMap::new(),
            reading: false,
            strict: false,
        }
    }
    /// The package in one folder of the store, such as
    /// `.pnpm/vue@3.5.22/node_modules/vue`, once it is the one that the
    /// folder names.
    fn package(&mut self, folder: &Path) -> Result<Package> {
        if let Some(found) = self.folders.get(folder) {
            return found.clone().map_err(|code| anyhow::anyhow!(code));
        }
        let found = self.read(folder);
        let kept = found
            .as_ref()
            .map(Clone::clone)
            .map_err(crate::policy::code);
        self.folders.insert(folder.into(), kept);
        found
    }
    /// Whether a file is right in the folder of a package, not deeper in it.
    fn holds(&mut self, modules: &Path, place: &Path) -> bool {
        let below = place.strip_prefix(modules).unwrap_or(place);
        let package = match parts(below)[..] {
            [".pnpm", dir, "node_modules", ..] if dir != "node_modules" => {
                let package = self.package(&modules.join(".pnpm").join(dir));
                package.ok().map(|p| p.at)
            }
            [".pnpm-store", version, "links", ref rest @ ..] if numbered(version) => {
                let links = modules.join(".pnpm-store").join(version).join("links");
                linked(&links, rest).map(|(package, ..)| package)
            }
            _ => None,
        };
        package.as_deref() == place.parent()
    }
    fn read(&self, folder: &Path) -> Result<Package> {
        let dir = folder.file_name().and_then(|s| s.to_str());
        let (name, rest) = dir.and_then(named).context("unknown_package")?;
        let package = folder.join("node_modules").join(&name);
        let meta = json(&package.join("package.json"))
            .ok()
            .context("unknown_package")?;
        let version = meta["version"].as_str().context("installed_version")?;
        // A long name ends in a hash in place of the rest of it.
        let after = rest.strip_prefix(version);
        ensure!(
            meta["name"] == name.as_str()
                && after.is_some_and(|s| s.is_empty() || s.starts_with('_')),
            "installed_version"
        );
        let listed = self.listed(&name, version)?;
        Ok(Package {
            at: package,
            id: format!("{name}@{version}"),
            listed,
        })
    }
    /// A package that pnpm unpacked in the store.
    fn unpacked(&mut self, package: &Path, name: &str, version: &str) -> Result<Package> {
        if let Some(found) = self.folders.get(package) {
            return found.clone().map_err(|code| anyhow::anyhow!(code));
        }
        let found = json(&package.join("package.json"))
            .ok()
            .filter(|meta| meta["name"] == name && meta["version"] == version)
            .context("installed_version")
            .and_then(|_| self.listed(name, version))
            .map(|listed| Package {
                at: package.to_owned(),
                id: format!("{name}@{version}"),
                listed,
            });
        let kept = found
            .as_ref()
            .map(Clone::clone)
            .map_err(crate::policy::code);
        self.folders.insert(package.into(), kept);
        found
    }
    /// The package in a store's `links` that a link leads to, `exact`ly, or
    /// that a file is in.
    fn linked(&mut self, links: &Path, place: &Path, exact: bool) -> Result<Package> {
        let below = place.strip_prefix(links).ok().context("unsafe_entry")?;
        let (package, full, version) = linked(links, &parts(below)).context("unsafe_entry")?;
        let inside = if exact {
            place == package
        } else {
            place.starts_with(&package)
        };
        ensure!(inside, "unsafe_entry");
        self.unpacked(&package, &full, version)
    }
    /// Whether both lockfiles list this package with the same download, from
    /// a registry with a hash of its contents. One that neither lists is
    /// from an earlier install. In between, the install isn't the one that
    /// the project asks for.
    fn listed(&self, name: &str, version: &str) -> Result<bool> {
        let key = format!("{name}@{version}");
        let ours = self.installed.packages.get(&key);
        let theirs = self.expected.packages.get(&key);
        if ours.is_none() && theirs.is_none() {
            return Ok(false);
        }
        ensure!(
            ours.is_some_and(|r| registry(r)) && theirs == ours,
            "lock_mismatch"
        );
        Ok(true)
    }
    /// The package or project that a link leads to, `exact`ly, or that a
    /// file is in.
    fn folder(&mut self, place: &Path, exact: bool) -> Result<Package> {
        if let Ok(below) = place.strip_prefix(&self.store) {
            let parts = parts(below);
            let [dir, "node_modules", ..] = parts[..] else {
                anyhow::bail!("unsafe_entry")
            };
            let folder = self.store.join(dir);
            let package = self.package(&folder)?;
            let inside = if exact {
                place == package.at
            } else {
                place.starts_with(&package.at)
            };
            ensure!(inside, "unsafe_entry");
            return Ok(package);
        }
        // A package in the shared store. Its own files are read to check
        // it, and nothing there is ever removed.
        if let Some(links) = self.links.clone()
            && place.starts_with(&links)
        {
            let found = self.linked(&links, place, exact);
            if let Err(e) = &found {
                // The lockfiles disagree on it, or the store has no such package.
                ensure!(crate::policy::code(e) != "installed_version", SHARED);
            }
            return found;
        }
        let t = self.t;
        let mut above = place.ancestors().take_while(|p| p.starts_with(&t.path));
        let project = if exact {
            above.next().filter(|p| self.project(p))
        } else {
            above.find(|p| self.project(p))
        };
        Ok(Package {
            at: project.context("unsafe_entry")?.into(),
            id: String::new(),
            listed: true,
        })
    }
    /// A project of the workspace: a folder outside every `node_modules`
    /// with a package file that Git tracks.
    fn project(&mut self, dir: &Path) -> bool {
        if let Some(known) = self.projects.get(dir) {
            return *known;
        }
        let inside = dir
            .strip_prefix(&self.t.path)
            .is_ok_and(|rel| !rel.components().any(|c| c.as_os_str() == "node_modules"));
        let known = inside && self.t.tracked(&dir.join("package.json")).is_ok();
        self.projects.insert(dir.into(), known);
        known
    }
    /// Check a package's file or link against what the store lists for the
    /// package. One that isn't listed, or not with this size, is somebody's own.
    /// So is one with other contents, which `settle` reads once it has all of
    /// them. A quick look leaves out the ones whose dates say enough.
    ///
    /// The store can't always say. Then the file goes by its place and time,
    /// and the person who chooses the install gets to know.
    fn compare(&mut self, store: &Path, package: &Package, place: &Path, e: &Entry) -> Answer {
        if !self.listings.contains_key(&package.at) {
            let found = self.listing(store, package);
            self.listings.insert(package.at.clone(), found);
        }
        if e.link.is_some() {
            // Packages come without links.
            return Answer::Changed;
        }
        let Some(listing) = &self.listings[&package.at] else {
            return Answer::Open;
        };
        // What a package's own scripts or a patch changed isn't in the list
        // when pnpm didn't record it. Python writes its files again by itself.
        let rel = place.strip_prefix(&package.at).unwrap_or(place);
        let patched = package_name(&package.id).is_some_and(|n| self.installed.patches(n));
        let made = listing.unrecorded || patched && !listing.recorded;
        let otherwise = match made || npm::compiled(rel) {
            true => Answer::Doubt,
            false => Answer::Changed,
        };
        let Some(name) = rel.to_str() else {
            return otherwise;
        };
        let known = listing.holds(name, e.size, same(&package.at, place));
        if !known.is_empty() {
            let doubts = self.doubts.entry(package.at.clone()).or_default();
            if !self.reading && dated(store, &known, e) {
                doubts.apart = true;
            } else {
                doubts.files.push(Doubt {
                    place: place.into(),
                    size: e.size,
                    at: npm::nanoseconds(e.mtime),
                    hashes: known.into_iter().map(|c| c.hash).collect(),
                    otherwise,
                });
            }
            return Answer::Fine;
        }
        // pnpm adds the commands of the packages that this one needs.
        let folder = rel.parent();
        if folder.is_some_and(|dir| dir.ends_with("node_modules/.bin")) {
            if shim(place).is_some() {
                return Answer::Fine;
            }
            if older(place) {
                return Answer::Doubt;
            }
        }
        // Versions before 12 take a Windows line ending off the first line of
        // a command. The store still has it as it was.
        let shorter = || {
            let mut files = listing.hashes(name).flat_map(|hash| by_hash(store, hash));
            script(place) && files.any(|from| shortened(&from, place, e.size))
        };
        match shorter() {
            true => Answer::Fine,
            false => otherwise,
        }
    }
    /// Compare what the files hold with what the store lists for them. One that
    /// can't be read isn't confirmed.
    ///
    /// Where pnpm copies its files, as on some Linux computers, each has the
    /// date of the install. Nobody changes as many packages as such an install
    /// writes at once, so a quick look takes a package that came whole and with
    /// many others as it is. It says that it left files `unread`, and nothing may
    /// go before a look that reads them all.
    fn settle(&mut self) -> Result<Settled> {
        let all = std::mem::take(&mut self.doubts);
        let mut doubts: Vec<_> = all.iter().collect();
        let mut unread = false;
        if !self.reading {
            let whole = whole(&all);
            doubts.retain(|(package, _)| !whole.contains(package.as_path()));
            unread = !whole.is_empty() || all.values().any(|doubts| doubts.apart);
        }
        let files = doubts
            .iter()
            .flat_map(|(at, doubts)| doubts.files.iter().map(move |d| (at.as_path(), d)));
        let files: Vec<_> = files.collect();
        let mut other = BTreeMap::new();
        for ((at, d), hash) in files.iter().zip(read(&files)?) {
            let twins = |hash: &str| {
                let name = d.place.strip_prefix(at).ok()?.to_str()?;
                let listing = self.listings.get(*at)?.as_ref()?;
                let mut twins = listing.others(name, d.size, same(at, &d.place)).into_iter();
                Some(twins.any(|c| c.hash == hash))
            };
            let answer = match hash {
                None => Answer::Doubt,
                Some(hash) if d.hashes.contains(&hash) || twins(&hash) == Some(true) => continue,
                Some(_) => d.otherwise,
            };
            let worst = other.entry(at.to_path_buf()).or_insert(answer);
            *worst = answer.max(*worst);
        }
        Ok(Settled {
            other: other.into_iter().collect(),
            unread,
        })
    }
    /// Whether someone saved the patch that they made in this `folder` of
    /// `.pnpm_patches`, or never changed anything in it. pnpm records what each
    /// patch that it applied made of a package. The lockfile that Git tracks has
    /// to name the patch, or a new install wouldn't apply it. It names the patch
    /// by its hash, and the file with it has to be one of those that Git `kept`.
    fn saved(
        &mut self,
        store: &Path,
        package: &Path,
        folder: &Path,
        root: &Path,
        files: &[&Entry],
        kept: &BTreeSet<String>,
    ) -> Result<bool> {
        let id = package.to_str().context("unknown_package")?;
        let name = package_name(id).context("unknown_package")?;
        self.open(store);
        let from = self.expected.packages.get(id);
        let Some(from) = from.and_then(|from| checksum(from)) else {
            return Ok(false);
        };
        let hashes = |lock: &Lockfile| lock.patched.get(name).cloned().unwrap_or_default();
        let (ours, theirs) = (hashes(&self.installed), hashes(&self.expected));
        let patches = ours.intersection(&theirs).filter(|p| kept.contains(*p));
        let patches = patches.cloned().collect();
        let index = self.indexes[store].as_ref();
        let Some(mut versions) = index.and_then(|i| i.versions(from, id, &patches)) else {
            return Ok(false);
        };
        for all in &mut versions {
            all.retain(|name, _| !finders(Path::new(name)));
        }
        let sizes: Option<BTreeMap<_, _>> = files
            .iter()
            .map(|e| Some((e.relative.strip_prefix(folder).ok()?.to_str()?, e.size)))
            .collect();
        let Some(sizes) = sizes else {
            return Ok(false);
        };
        let sized = |all: &index::Whole| {
            let listed = all.iter().map(|(name, c)| (name.as_str(), c.size));
            listed.eq(sizes.iter().map(|(name, size)| (*name, *size)))
        };
        versions.retain(sized);
        for name in sizes.keys() {
            if versions.is_empty() {
                break;
            }
            progress::expect(sizes[name]);
            let hash = sha512(&root.join(folder).join(name))?;
            versions.retain(|all| all[*name].hash == hash);
        }
        Ok(!versions.is_empty())
    }
    /// Whether a package's file is one that the store keeps under the hash of
    /// its contents. Deleting its name here then leaves the store's.
    fn stored(&self, store: &Path, package: &Package, place: &Path, e: &Entry) -> bool {
        let listing = self.listings.get(&package.at).and_then(Option::as_ref);
        let rel = place.strip_prefix(&package.at).ok().and_then(Path::to_str);
        let (Some(listing), Some(rel)) = (listing, rel) else {
            return false;
        };
        let mut files = listing.hashes(rel).flat_map(|hash| by_hash(store, hash));
        files.any(|file| {
            let m = file.symlink_metadata();
            m.is_ok_and(|m| m.is_file() && (m.dev(), m.ino()) == (e.identity.dev, e.identity.ino))
        })
    }
    fn open(&mut self, store: &Path) {
        if !self.indexes.contains_key(store) {
            self.indexes.insert(store.into(), Store::open(store));
        }
    }
    fn listing(&mut self, store: &Path, package: &Package) -> Option<Listing> {
        self.open(store);
        let index = self.indexes.get(store)?.as_ref()?;
        if !package.listed {
            return index.earlier(&package.id);
        }
        let from = checksum(self.installed.packages.get(&package.id)?)?;
        index.listed(from, &package.id)
    }
    /// A command in `.bin`. pnpm writes each as a short shell script that
    /// runs a file of a package. The package has to name the file for this
    /// command. One from before pnpm 11 counts only with a store that can say what
    /// is in the packages.
    fn command(&mut self, home: &Path, shim: &Path, command: &str) -> Result<bool> {
        const UNSAFE: &str = "unsafe_entry";
        let Some((file, old)) = self::shim(shim) else {
            anyhow::bail!(if older(shim) { UNCONFIRMED } else { UNSAFE });
        };
        self.open(home);
        ensure!(!old || self.indexes[home].is_some(), UNCONFIRMED);
        let package = self.folder(&file, false)?;
        ensure!(package.listed, "lock_mismatch");
        let folder = package.at;
        let meta = json(&folder.join("package.json")).ok().context(UNSAFE)?;
        let name = meta["name"].as_str().unwrap_or_default();
        // A package with one command names it after itself.
        let named = match &meta["bin"] {
            Value::String(file) if name.rsplit('/').next() == Some(command) => Some(file.as_str()),
            Value::Object(commands) => commands.get(command).and_then(Value::as_str),
            _ => None,
        };
        let named = named.and_then(|f| land(&folder, Path::new(f)));
        ensure!(named == Some(file), UNSAFE);
        Ok(true)
    }
}

/// The file that a command in `.bin` runs, when the command is one of the
/// short shell scripts that pnpm writes, and whether that was pnpm 10 or
/// earlier. Later ones name the file in their last line.
fn shim(place: &Path) -> Option<(PathBuf, bool)> {
    let text = String::from_utf8(disk::read(place, 64 * 1024).ok()?).ok()?;
    let last = text.trim_end().lines().last()?;
    // A command for a package of a shared store names its file by its whole
    // path.
    let find = |to: &str| match Path::new(to) {
        to if to.is_absolute() => Some(to.to_owned()).filter(|p| disk::valid_path(p)),
        to => land(place.parent()?, to),
    };
    if let Some(to) = last.strip_prefix("# cmd-shim-target=") {
        let file = text.starts_with("#!/bin/sh\n").then(|| find(to))??;
        return Some((file, false));
    }
    let old = OldShim::read(&text)?;
    let file = behind(&find(old.file)?);
    old.runs(&file).then_some((file, true))
}
/// Whether this begins like a command from pnpm. Versions such as 10.8 go on in
/// other words than `OLD_SHIM`.
fn older(place: &Path) -> bool {
    let text = disk::read(place, 64 * 1024).unwrap_or_default();
    text.starts_with(b"#!/bin/sh\nbasedir=$(dirname ")
}
/// The same file by the folder that its package is in. pnpm 10 names it by the link
/// to that folder beside the command.
fn behind(file: &Path) -> PathBuf {
    let link = file.ancestors().skip(1).find_map(|folder| {
        let to = edited::package(folder).then(|| disk::read_link(folder).ok())??;
        let package = land(folder.parent()?, &to)?;
        Some(package.join(file.strip_prefix(folder).ok()?))
    });
    link.unwrap_or_else(|| file.to_owned())
}
/// How each command of pnpm 10 and earlier begins.
const OLD_SHIM: &str = r#"#!/bin/sh
basedir=$(dirname "$(echo "$0" | sed -e 's,\\,/,g')")

case `uname` in
    *CYGWIN*|*MINGW*|*MSYS*)
        if command -v cygpath > /dev/null 2>&1; then
            basedir=`cygpath -w "$basedir"`
        fi
    ;;
esac

"#;
/// A command from pnpm 10 or earlier. It has no line that names its file, so all
/// of it has to be as pnpm writes it.
struct OldShim<'a> {
    /// What runs the file, with its arguments, unless it runs by itself.
    program: Option<(&'a str, &'a str)>,
    /// From the folder of the command, or a whole path.
    file: &'a str,
}
impl<'a> OldShim<'a> {
    fn read(text: &'a str) -> Option<Self> {
        let mut rest = text.strip_prefix(OLD_SHIM)?;
        const PATHS: &str = "if [ -z \"$NODE_PATH\" ]; then\n  export NODE_PATH=\"";
        if let Some(paths) = rest.strip_prefix(PATHS) {
            let (paths, again) = paths.split_once("\"\nelse\n  export NODE_PATH=\"")?;
            if paths.contains(['"', '$', '`', '\\', '\n']) {
                return None;
            }
            let after = again.strip_prefix(paths)?;
            rest = after.strip_prefix(":$NODE_PATH\"\nfi\n")?;
        }
        let named = |file: &'a str| {
            let file = file.strip_prefix('"')?.strip_suffix('"')?;
            let file = file.strip_prefix("$basedir/").unwrap_or(file);
            (!file.contains(['"', '$', '`', '\\', '\n'])).then_some(file)
        };
        let Some(rest) = rest.strip_prefix("if [ -x \"$basedir/") else {
            let file = rest.strip_suffix("   \"$@\"\nexit $?\n")?;
            return Some(Self {
                program: None,
                file: named(file)?,
            });
        };
        // The program beside the command when there is one, or else any.
        let (program, rest) = rest.split_once("\" ]; then\n  exec \"$basedir/")?;
        let rest = rest.strip_prefix(program)?.strip_prefix("\" ")?;
        let (what, rest) = rest.split_once(" \"$@\"\nelse\n  exec ")?;
        let again = rest.strip_prefix(program)?.strip_prefix(' ')?;
        if again.strip_prefix(what)? != " \"$@\"\nfi\n" {
            return None;
        }
        let at = what.strip_suffix('"')?.rfind('"')?;
        let arguments = what[..at].strip_suffix(' ')?;
        Some(Self {
            program: Some((program, arguments)),
            file: named(&what[at..])?,
        })
    }
    /// Whether pnpm would write this program and these arguments for the file. It
    /// takes them from the file's first line, or else goes by its ending.
    fn runs(&self, file: &Path) -> bool {
        let mut start = [0; 4096];
        let read = disk::regular_file(file).and_then(|f| Ok(f.read_at(&mut start, 0)?));
        let start = String::from_utf8_lossy(&start[..read.unwrap_or_default()]);
        let line = start.trim_start().lines().next().unwrap_or_default();
        let Some(line) = line.trim_end_matches('\r').strip_prefix("#!") else {
            let ending = file.extension().unwrap_or_default().to_ascii_lowercase();
            let ours = match ending.to_str() {
                Some("js" | "cjs" | "mjs") => ("node", ""),
                Some("cmd" | "bat") => ("cmd", "/C"),
                Some("ps1") => ("pwsh", ""),
                Some("sh") => ("sh", ""),
                // One that runs by itself. The package's own script can have put
                // it in the place of the one for Node.js that pnpm saw, as
                // esbuild's does.
                _ => return matches!(self.program, None | Some(("node", ""))),
            };
            return self.program == Some(ours);
        };
        let mut line = line.trim_start();
        if let Some(rest) = line.strip_prefix("/usr/bin/env") {
            line = rest.trim_start();
            line = line.strip_prefix("-S").map_or(line, str::trim_start);
        }
        let end = line.find([' ', '\t']).unwrap_or(line.len());
        self.program == Some(line.split_at(end))
    }
}

/// Says whether another name in a package's folder leads to this file. Two names
/// that differ only in case are one file on most Macs.
fn same(package: &Path, place: &Path) -> impl Fn(&str) -> bool {
    let find = |path: &Path| path.symlink_metadata().map(|m| (m.dev(), m.ino()));
    move |name| matches!((find(&package.join(name)), find(place)), (Ok(a), Ok(b)) if a == b)
}
/// Whether a file's date shows that it is as pnpm left it. A file that shares its
/// contents with the store's has the date of that one, and pnpm notes when it
/// last checked those. It does so right after it writes them, so anything
/// later is an edit. One from before that check can be an edit too, when pnpm
/// had to write the store's file again. Then the two dates differ.
fn dated(store: &Path, known: &[Contents], e: &Entry) -> bool {
    let at = npm::nanoseconds(e.mtime);
    let same = |file: PathBuf| {
        let m = file.symlink_metadata();
        m.is_ok_and(|m| m.is_file() && m.len() == e.size && disk::written(&m) == e.mtime)
    };
    known.iter().any(|c| {
        // The check has only whole milliseconds.
        let after = c.checked.map(|ms| at - i128::from(ms) * MILLISECOND);
        after.is_some_and(|after| {
            let written = after <= 2 * MILLISECOND;
            let just = after >= -100 * MILLISECOND;
            written && (just || by_hash(store, &c.hash).into_iter().any(same))
        })
    })
}
/// The packages that came whole and with many others, by the dates of their files.
fn whole(all: &BTreeMap<PathBuf, Doubts>) -> BTreeSet<&Path> {
    let mut dates: Vec<_> = all
        .iter()
        .flat_map(|(package, doubts)| doubts.files.iter().map(move |d| (d.at, package)))
        .collect();
    dates.sort_unstable();
    // From when to when pnpm wrote without a pause, and how many packages.
    let mut runs = vec![];
    for run in dates.chunk_by(|a, b| b.0 - a.0 < npm::PAUSE) {
        let packages: BTreeSet<_> = run.iter().map(|(_, package)| package).collect();
        runs.push((run[0].0..=run[run.len() - 1].0, packages.len()));
    }
    let whole = |doubts: &Doubts| {
        let at = |(run, packages): &&(std::ops::RangeInclusive<i128>, usize)| {
            *packages > edited::MANY && doubts.files.iter().all(|d| run.contains(&d.at))
        };
        !doubts.apart && runs.iter().find(at).is_some()
    };
    let all = all.iter().filter(|(_, doubts)| whole(doubts));
    all.map(|(package, _)| package.as_path()).collect()
}
/// The hash of what each of these files holds, or nothing for one that can't be
/// read. Several are read at a time. Fails only when someone stops it.
fn read(files: &[(&Path, &Doubt)]) -> Result<Vec<Option<String>>> {
    const PART: usize = 32;
    progress::expect(files.iter().map(|(_, d)| d.size).sum());
    let mut hashes = vec![None; files.len()];
    let readers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let readers = readers.min(8).min(files.len().div_ceil(PART));
    let parts = Mutex::new(files.chunks(PART).zip(hashes.chunks_mut(PART)));
    let shown = progress::share();
    let read = || -> Result<()> {
        loop {
            let part = parts.lock().expect("a reader panicked").next();
            let Some((files, hashes)) = part else {
                return Ok(());
            };
            for ((_, d), hash) in files.iter().zip(hashes) {
                *hash = sha512(&d.place).ok();
                progress::go_on()?;
            }
        }
    };
    std::thread::scope(|scope| {
        let start = |_| {
            scope.spawn(|| {
                let _shown = shown.show();
                read()
            })
        };
        let all: Vec<_> = (1..readers).map(start).collect();
        let here = read();
        let done = all
            .into_iter()
            .map(|t| t.join().expect("a reader panicked"));
        done.fold(here, Result::and)
    })?;
    Ok(hashes)
}
fn sha512(place: &Path) -> Result<String> {
    let file = disk::regular_file(place)?;
    let m = file.metadata()?;
    let mut hash = Sha512::new();
    disk::read_through(file, &m, &mut |part| hash.update(part))?;
    Ok(crate::hex(&hash.finalize()))
}

/// Where a store keeps the file with this hash, which depends on whether it can
/// run as a program. There may be none.
fn by_hash(store: &Path, hash: &str) -> Vec<PathBuf> {
    if !hex(hash, 128) {
        return vec![];
    }
    let (folder, name) = hash.split_at(2);
    let folder = store.join("files").join(folder);
    let names = [name.to_string(), format!("{name}-exec")];
    names.map(|name| folder.join(name)).into()
}
/// Whether a file of this `size` is one of the store's without the Windows
/// line ending of its first line.
fn shortened(from: &Path, place: &Path, size: u64) -> bool {
    let longer = |m: &Metadata| m.is_file() && m.len() == size + 1 && m.len() <= SCRIPT;
    if !from.symlink_metadata().is_ok_and(|m| longer(&m)) {
        return false;
    }
    let (Ok(mut text), Ok(found)) = (disk::read(from, SCRIPT), disk::read(place, SCRIPT)) else {
        return false;
    };
    let end = text.iter().position(|b| *b == b'\n').unwrap_or_default();
    if end == 0 || text[end - 1] != b'\r' {
        return false;
    }
    text.remove(end - 1);
    text == found
}

/// Whether a file starts by naming the program that runs it.
fn script(place: &Path) -> bool {
    let mut start = [0; 2];
    let file = disk::regular_file(place).ok();
    file.is_some_and(|file| file.read_exact_at(&mut start, 0).is_ok()) && start == *b"#!"
}

/// Whether a package came from a registry with a hash of its contents, so
/// pnpm can download the same files again.
fn registry(resolution: &str) -> bool {
    checksum(resolution).is_some()
}
/// That hash, as in `sha512-…`.
fn checksum(resolution: &str) -> Option<&str> {
    let hash = resolution.strip_prefix("{integrity: ")?.strip_suffix('}')?;
    let plain = |h: &str| {
        !h.is_empty()
            && h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
    };
    hash.strip_prefix("sha512-")
        .is_some_and(plain)
        .then_some(hash)
}

/// What a pnpm lockfile says: the projects it installs for, and where each
/// package came from.
#[derive(Debug, Default)]
struct Lockfile {
    importers: BTreeSet<String>,
    /// Each package as `name@version`, with its `resolution` as pnpm wrote
    /// it. That is empty for one without any, or with two that differ.
    packages: BTreeMap<String, String>,
    /// The names of those that the project changes with patches of its own, with
    /// the hash of each patch.
    patched: BTreeMap<String, BTreeSet<String>>,
}
impl Lockfile {
    fn patches(&self, name: &str) -> bool {
        self.patched.contains_key(name)
    }
    fn read(path: &Path) -> Result<Self> {
        let text = disk::read(path, LOCKFILE).ok().context(UNREADABLE)?;
        String::from_utf8(text)
            .ok()
            .and_then(|text| Self::parse(&text))
            .context(UNREADABLE)
    }
    /// pnpm writes its lockfile in a fixed shape: a key at the start of a
    /// line for each part, and two spaces before each entry of a part. Only
    /// that shape is read, line by line. The file may hold more than one
    /// document, and a lockfile in any other shape can't be read at all. A
    /// part that was skipped would make a listed package look like one that
    /// an earlier install left.
    fn parse(text: &str) -> Option<Self> {
        let mut found = Self::default();
        let mut version = false;
        let mut part = "";
        let mut package: Option<String> = None;
        let mut entries = false;
        let mut twice = BTreeSet::new();
        // The package that the last patch is for.
        let mut patch = None;
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if !line.starts_with(' ') {
                (part, package, entries) = ("", None, false);
                if line == "---" {
                    continue;
                }
                // A part of a document. Its name is a plain word, which YAML
                // reads as it stands. Every document has to be of the version
                // this reads.
                let (name, rest) = line.split_once(':')?;
                let plain = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric());
                let known = match name {
                    "lockfileVersion" => rest == " '9.0'",
                    "importers" | "packages" => matches!(rest, "" | " {}"),
                    _ => true,
                };
                if !plain || !known {
                    return None;
                }
                version |= name == "lockfileVersion";
                if rest.is_empty() {
                    part = name;
                }
                continue;
            }
            let entry = line.strip_prefix("  ").filter(|s| !s.starts_with(' '));
            if matches!(part, "importers" | "packages") {
                // Entries set in by more or fewer spaces would be missed.
                entries |= entry.is_some();
                if !entries {
                    return None;
                }
            }
            match (part, entry) {
                ("importers", Some(entry)) => {
                    let name = entry.strip_suffix(':').or(entry.strip_suffix(": {}"))?;
                    found.importers.insert(unquote(name)?);
                }
                ("packages", Some(entry)) => {
                    let key = unquote(entry.strip_suffix(':')?)?;
                    found.packages.entry(key.clone()).or_default();
                    package = Some(key);
                }
                // For some versions or for all. A name that doesn't read as one
                // stands for no package, so its patch changes nothing here.
                ("patchedDependencies", Some(entry)) => {
                    patch = package_name(entry.trim_start_matches(['\'', '"']));
                    let hashes = patch.map(|name| found.patched.entry(name.into()).or_default());
                    // pnpm 10 writes the hash on a line of its own.
                    let hash = entry.rsplit_once(": ").map(|(_, hash)| hash.to_owned());
                    if let Some(hashes) = hashes {
                        hashes.extend(hash);
                    }
                }
                ("patchedDependencies", None) => {
                    let hash = line.strip_prefix("    hash: ").map(str::to_owned);
                    let hashes = patch.and_then(|name| found.patched.get_mut(name));
                    if let Some(hashes) = hashes {
                        hashes.extend(hash);
                    }
                }
                ("packages", None) => {
                    let Some(resolution) = line.strip_prefix("    resolution: ") else {
                        continue;
                    };
                    let key = package.take()?;
                    let earlier = found.packages.insert(key.clone(), resolution.into());
                    if earlier.is_some_and(|r| !r.is_empty() && r != resolution) {
                        twice.insert(key);
                    }
                }
                _ => {}
            }
        }
        // Nothing says which of two different downloads was installed.
        for key in twice {
            found.packages.insert(key, String::new());
        }
        version.then_some(found)
    }
}
/// The name of a package at the start of a text such as `@vue/shared@3.5.22`.
/// No name has these characters after its first.
fn package_name(text: &str) -> Option<&str> {
    let end = 1 + text.get(1..)?.find(['@', ':', '\'', '"', ' '])?;
    Some(&text[..end])
}
/// A key as pnpm writes it: bare, or in single quotes when it has to be.
fn unquote(key: &str) -> Option<String> {
    if let Some(inner) = key.strip_prefix('\'').and_then(|k| k.strip_suffix('\'')) {
        let text = inner.replace("''", "'");
        return (!inner.replace("''", "").contains('\'')).then_some(text);
    }
    let plain = !key.is_empty() && !key.contains(['\'', '"', '#', ' ', '{', '[', ',']);
    plain.then(|| key.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "\
---
lockfileVersion: '9.0'

importers:

  .:
    configDependencies: {}

packages:

  '@pnpm/exe@12.8.1':
    resolution: {integrity: sha512-AAAA}

---
lockfileVersion: '9.0'

settings:
  autoInstallPeers: true

importers:

  .:
    devDependencies:
      vite:
        specifier: 8.4.4
        version: 8.4.4

  packages/util: {}

packages:

  '@vue/shared@3.5.22':
    resolution: {integrity: sha512-BBBB}

  vite@8.4.4:
    resolution: {integrity: sha512-CCCC}
    engines: {node: ^20.19.0 || >=22.12.0}
    hasBin: true

  local@1.0.0:
    resolution: {directory: ../local, type: directory}

snapshots:

  vite@8.4.4:
    optional: true
";

    #[test]
    fn reads_the_parts_of_a_lockfile_that_say_where_packages_came_from() {
        let lock = Lockfile::parse(LOCK).unwrap();
        let importers: Vec<_> = lock.importers.iter().map(String::as_str).collect();
        assert_eq!(importers, [".", "packages/util"]);
        assert_eq!(lock.packages["vite@8.4.4"], "{integrity: sha512-CCCC}");
        assert!(registry(&lock.packages["@vue/shared@3.5.22"]));
        assert!(registry(&lock.packages["@pnpm/exe@12.8.1"]));
        assert!(!registry(&lock.packages["local@1.0.0"]));
        assert_eq!(lock.packages.len(), 4);
    }

    #[test]
    fn only_a_patched_package_counts_as_patched() {
        let patched = |entries: &str| {
            let text =
                format!("{LOCK}\npatchedDependencies:\n{entries}\noverrides:\n  no@1.0.0: 1.0.1\n");
            let found = Lockfile::parse(&text).unwrap().patched;
            let found = found.into_iter().map(|(name, hashes)| {
                let hashes: Vec<_> = hashes.into_iter().collect();
                format!("{name}={}", hashes.join("+"))
            });
            found.collect::<Vec<_>>().join(" ")
        };
        // As pnpm 10 writes it, and as later versions do.
        let long = "  is-odd@3.0.1:\n    hash: 01ab\n    path: patches/is-odd@3.0.1.patch\n";
        assert_eq!(patched(long), "is-odd=01ab");
        let short = "  '@vue/shared@3.5.22': 01ab\n  vite: 02cd\n  a@>=1.0.0 <2.0.0: 03ef\n  \"b@*\": 04ab\n";
        assert_eq!(patched(short), "@vue/shared=01ab a=03ef b=04ab vite=02cd");
        // A patch for each of two versions.
        assert_eq!(patched("  a@1.0.0: 01ab\n  a@2.0.0: 02cd\n"), "a=01ab+02cd");
        assert_eq!(patched(""), "");
        assert_eq!(patched("  é\n  @\n  :\n"), "");
        assert!(Lockfile::parse(LOCK).unwrap().patched.is_empty());
        assert_eq!(package_name("vue@3.5.22"), Some("vue"));
        assert_eq!(package_name(""), None);
    }

    /// pnpm 10 puts no line at the end that names the file, so an edit anywhere
    /// in the command shows.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_command_of_pnpm_10_counts_only_as_pnpm_wrote_it() {
        let paths = "if [ -z \"$NODE_PATH\" ]; then\n  export NODE_PATH=\"/a b/node_modules:/c\"\nelse\n  export NODE_PATH=\"/a b/node_modules:/c:$NODE_PATH\"\nfi\n";
        let run = |program: &str, arguments: &str| {
            let file = "\"$basedir/../vite/bin/vite.js\" \"$@\"";
            format!(
                "if [ -x \"$basedir/{program}\" ]; then\n  exec \"$basedir/{program}\" {arguments} {file}\nelse\n  exec {program} {arguments} {file}\nfi\n"
            )
        };
        let read = |text: &str| {
            let found = OldShim::read(text)?;
            Some((found.program, found.file)).map(|(p, f)| format!("{p:?} {f}"))
        };
        let node = "Some((\"node\", \"\")) ../vite/bin/vite.js";
        let whole = format!("{OLD_SHIM}{paths}{}", run("node", ""));
        assert_eq!(read(&whole).as_deref(), Some(node));
        let short = format!("{OLD_SHIM}{}", run("node", ""));
        assert_eq!(read(&short).as_deref(), Some(node));
        let more = format!("{OLD_SHIM}{paths}{}", run("node", " --flag=\"x\""));
        let found = r#"Some(("node", " --flag=\"x\"")) ../vite/bin/vite.js"#;
        assert_eq!(read(&more).as_deref(), Some(found));
        let itself = format!("{OLD_SHIM}\"$basedir/../a/b\"   \"$@\"\nexit $?\n");
        assert_eq!(read(&itself).as_deref(), Some("None ../a/b"));
        for (from, to) in [
            ("exec node ", "exec node --inspect "),
            ("exec node ", "exec tsx "),
            ("fi\n", "fi\n# mine\n"),
            ("esac\n", "esac\necho mine\n"),
            ("/c:$NODE_PATH", "/d:$NODE_PATH"),
            ("/a b/", "$(mine)/"),
            ("vite.js", "$(mine).js"),
            ("exec \"$basedir/node\"", "exec \"$basedir/mine\""),
        ] {
            let other = whole.replace(from, to);
            assert_ne!(other, whole, "{from}");
            assert_eq!(read(&other), None, "{other}");
        }
        assert_eq!(read(""), None);
        assert_eq!(read(OLD_SHIM), None);

        // The program and its arguments come from the file's first line.
        let tmp = crate::disposable::folder().unwrap();
        let modules = tmp.path().canonicalize().unwrap().join("node_modules");
        let package = modules.join(".pnpm/vite@1.0.0/node_modules/vite");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::create_dir_all(modules.join(".bin")).unwrap();
        std::os::unix::fs::symlink(".pnpm/vite@1.0.0/node_modules/vite", modules.join("vite"))
            .unwrap();
        let file = package.join("bin/vite.js");
        let command = modules.join(".bin/vite");
        for (first, program, arguments, ours) in [
            ("#!/usr/bin/env node", "node", "", true),
            ("#!/usr/bin/env node\r", "node", "", true),
            ("#! /usr/bin/node", "/usr/bin/node", "", true),
            ("#!/usr/bin/env -S node --flag", "node", " --flag", true),
            ("#!/usr/bin/env node --flag", "node", " --mine", false),
            ("#!/usr/bin/env node", "node", " --mine", false),
            ("#!/usr/bin/env node", "tsx", "", false),
            ("#!/usr/bin/env node", "nod", "e", false),
            ("import x", "node", "", true),
            ("import x", "node", " --mine", false),
            ("import x", "tsx", "", false),
        ] {
            std::fs::write(&file, format!("{first}\nimport y\n")).unwrap();
            let text = format!("{OLD_SHIM}{paths}{}", run(program, arguments));
            std::fs::write(&command, text).unwrap();
            // It names the file by the link beside it.
            let expected = ours.then(|| (file.clone(), true));
            assert_eq!(shim(&command), expected, "{first} {program}{arguments}");
        }
        // Without such a line, the file's ending says which program it is.
        for (name, first, program, ours) in [
            ("a.CJS", "import x", Some(("node", "")), true),
            ("a.sh", "echo", Some(("sh", "")), true),
            ("a.sh", "echo", Some(("node", "")), false),
            ("a.cmd", "echo", Some(("cmd", "/C")), true),
            ("a.cmd", "echo", Some(("cmd", "")), false),
            ("a.js", "import x", None, false),
            ("a", "#!/bin/sh", Some(("/bin/sh", "")), true),
            ("a", "#!/bin/sh", None, false),
            ("a", "\u{7f}ELF", None, true),
            // esbuild's script puts the program there after pnpm wrote this.
            ("a", "\u{7f}ELF", Some(("node", "")), true),
            ("a", "\u{7f}ELF", Some(("node", " --mine")), false),
            ("a", "\u{7f}ELF", Some(("tsx", "")), false),
        ] {
            let other = package.join("bin").join(name);
            std::fs::write(&other, first).unwrap();
            let command = OldShim { program, file: "" };
            assert_eq!(command.runs(&other), ours, "{name} {first:?} {program:?}");
        }
        std::fs::remove_file(&file).unwrap();
        std::fs::write(&command, &whole).unwrap();
        assert_eq!(shim(&command), Some((file, true)));
    }

    #[test]
    fn a_lockfile_in_another_shape_is_not_read() {
        for text in [
            // No version this reader knows.
            "lockfileVersion: '6.0'\n\npackages:\n\n  a@1.0.0:\n    resolution: {integrity: sha512-A}\n",
            // An entry in another style.
            "lockfileVersion: '9.0'\n\npackages:\n\n  a@1.0.0: {resolution: {integrity: sha512-A}}\n",
            // A whole part in another style, or under a quoted name.
            "lockfileVersion: '9.0'\n\npackages: {a@1.0.0: {resolution: {integrity: sha512-A}}}\n",
            "lockfileVersion: '9.0'\n\n'packages':\n\n  a@1.0.0:\n    resolution: {integrity: sha512-A}\n",
            "lockfileVersion: '9.0'\n\n\"pack\\u0061ges\":\n\n  a@1.0.0:\n    resolution: {integrity: sha512-A}\n",
            "lockfileVersion: '9.0'\n\n? packages\n:\n  a@1.0.0:\n    resolution: {integrity: sha512-A}\n",
            "{lockfileVersion: '9.0', packages: {a@1.0.0: {resolution: {integrity: sha512-A}}}}\n",
            // Entries set in by another number of spaces.
            "lockfileVersion: '9.0'\n\npackages:\n\n    a@1.0.0:\n        resolution: {integrity: sha512-A}\n",
            "lockfileVersion: '9.0'\n\npackages:\n\n a@1.0.0:\n  resolution: {integrity: sha512-A}\n",
            "lockfileVersion: '9.0'\n\nimporters: {.: {}}\n",
            // A key in double quotes.
            "lockfileVersion: '9.0'\n\npackages:\n\n  \"a@1.0.0\":\n    resolution: {integrity: sha512-A}\n",
        ] {
            assert!(Lockfile::parse(text).is_none(), "{text}");
        }
        let empty = "lockfileVersion: '9.0'\n\nimporters:\n\n  .: {}\n\npackages: {}\n";
        assert!(Lockfile::parse(empty).unwrap().packages.is_empty());
        let twice = format!(
            "{LOCK}---\nlockfileVersion: '9.0'\n\npackages:\n\n  vite@8.4.4:\n    resolution: {{integrity: sha512-DDDD}}\n"
        );
        // It still counts as listed, so it can't pass for one that an
        // earlier install left. Neither can one without a resolution.
        assert_eq!(Lockfile::parse(&twice).unwrap().packages["vite@8.4.4"], "");
        let bare =
            "lockfileVersion: '9.0'\n\npackages:\n\n  a@1.0.0:\n    engines: {node: '>=18'}\n";
        assert_eq!(Lockfile::parse(bare).unwrap().packages["a@1.0.0"], "");
        assert!(!registry(""));
    }

    #[test]
    fn names_a_store_folder_by_the_package_it_holds() {
        assert_eq!(named("vue@3.5.22"), Some(("vue".into(), "3.5.22")));
        assert_eq!(
            named("@vue+server-renderer@3.5.22_vue@3.5.22"),
            Some(("@vue/server-renderer".into(), "3.5.22_vue@3.5.22"))
        );
        assert_eq!(named("lock.yaml"), None);
        assert_eq!(named("@scope"), None);
    }

    #[test]
    fn works_out_links_without_following_them() {
        let dir = Path::new("/w/packages/web/node_modules");
        assert_eq!(
            land(
                dir,
                Path::new("../../../node_modules/.pnpm/vue@3.5.22/node_modules/vue")
            ),
            Some("/w/node_modules/.pnpm/vue@3.5.22/node_modules/vue".into())
        );
        assert_eq!(land(dir, Path::new("/etc")), None);
        assert_eq!(land(Path::new("/w"), Path::new("../../..")), None);
    }
}
