//! Copies of the files that only a removed worktree had, such as `.env` or a
//! local database. Git can't bring those back. Each removal has a private
//! folder with a record beside the files. The journal doesn't mention it,
//! because an earlier Botmop would drop that and leave the copy forever.
use crate::{
    artifact::{self, Kind, edited},
    disk::{self, Entry, Held, Manifest},
    git::Tree,
    journal::{self, Phase, Receipt},
    policy::DAY,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// How long a copy stays unless a person chose another time.
pub const DAYS: u64 = 30;
const LIMIT: &str = "copies.json";
const RECORD: &str = "record.json";
/// The folders a restore makes, until they are in the record.
const LOG: &str = "made.log";
/// The largest record that restore and expiry read.
const RECORD_LIMIT: u64 = 256 * 1024 * 1024;
const FILES: &str = "files";
/// Where `pnpm patch` puts a package to edit, inside `node_modules`. The edits
/// are nowhere else until someone saves the patch.
const PATCHES: &str = ".pnpm_patches";
/// From when the time limit of a copy counts while nobody has decided about it,
/// which is the start of the year 3000. Every version of Botmop keeps it then.
pub const UNDECIDED: u64 = 32_503_680_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Content {
    Folder,
    File {
        bytes: u64,
        digest: String,
    },
    /// Where a symbolic link points. Nothing is followed or copied.
    Link(PathBuf),
}
/// A folder that a restore made, and which one it is, so that one that
/// takes its place keeps its own settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Made {
    path: PathBuf,
    folder: disk::Identity,
}
/// One line in the log of a restore. The record names every file in the copy, so
/// writing it again for each new folder would take longer with each of them.
#[derive(Debug, Serialize, Deserialize)]
struct Note {
    path: PathBuf,
    /// The folder about to go there. None once it couldn't.
    folder: Option<disk::Identity>,
}
/// The worktree, or a folder Git has that holds what the copy has, with the
/// access it gave. Git makes these again with its own settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Around {
    path: PathBuf,
    mode: u32,
    group: u32,
}
/// One file, link or folder, with its place in the worktree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Item {
    path: PathBuf,
    mode: u32,
    /// Who may share it, with the mode's group bits.
    #[serde(default)]
    group: Option<u32>,
    content: Content,
}
/// A worktree's folder and the one Git has for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Folders {
    root: disk::Identity,
    admin: disk::Identity,
}
impl Folders {
    fn of(t: &Tree) -> Self {
        let (root, admin) = (t.root_id.clone(), t.admin_id.clone());
        Self { root, admin }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    /// When it was made, or when a restore last began to use it. `UNDECIDED` from
    /// when Botmop puts the worktree back by itself until a person restores or
    /// discards it.
    pub at: u64,
    /// Tells the worktree apart from any other, also after it moved.
    worktree: String,
    /// The worktree that a restore made from the commit, which gets the files.
    #[serde(default)]
    restored: Option<String>,
    /// The folders of those two. They also say when each was made, which
    /// tells apart two worktrees that got the same numbers one after another.
    /// Versions up to 0.3.20 didn't note them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree_at: Option<Folders>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restored_at: Option<Folders>,
    /// Folders that a restore which stopped partway made, whose own settings
    /// would refuse new files. The restore that finishes gives them those.
    #[serde(default)]
    made: Vec<Made>,
    #[serde(default)]
    around: Vec<Around>,
    items: Vec<Item>,
}
impl Saved {
    /// Whether this waits for a person, without any time limit.
    pub fn undecided(&self) -> bool {
        self.at == UNDECIDED
    }
    /// Whether the files are of this worktree.
    fn from(&self, t: &Tree) -> Result<bool> {
        let there = Folders::of(t);
        let same = self.worktree_at.as_ref().is_none_or(|at| *at == there);
        Ok(same && self.worktree == t.itself()?)
    }
    /// Whether a restore named the worktree that gets the files.
    pub fn handed(&self) -> bool {
        self.restored.is_some()
    }
    /// Whether this worktree has everything that is in the copy, unchanged.
    pub fn all_in(&self, root: &Path) -> bool {
        self.items.iter().all(|item| {
            let place = root.join(&item.path);
            match &item.content {
                Content::Folder => disk::identity(&place).is_ok(),
                Content::File { digest, .. } => disk::digest(&place).is_ok_and(|d| d == *digest),
                Content::Link(to) => disk::read_link(&place).is_ok_and(|now| now == *to),
            }
        })
    }
    /// Files and links. The folders only hold them.
    pub fn files(&self) -> usize {
        let held = |i: &&Item| !matches!(i.content, Content::Folder);
        self.items.iter().filter(held).count()
    }
    /// The packages in an install that it has, and what someone put beside them.
    /// Most package managers undo such changes with the next install.
    pub fn packages(&self) -> Vec<PathBuf> {
        let held = self.items.iter();
        let held = held.filter(|i| !matches!(i.content, Content::Folder));
        let files = held.map(|i| i.path.as_path());
        // pnpm and Yarn leave these as they are.
        let files = files.filter(|p| !unplugged(p) && !p.iter().any(|part| part == PATCHES));
        let all: BTreeSet<_> = files
            .filter_map(|p| p.ancestors().find(|p| edited::package(p)))
            .collect();
        let inside = |p: &Path| p.ancestors().skip(1).any(|around| all.contains(around));
        let all = all.iter().filter(|p| !inside(p));
        all.map(|p| p.to_path_buf()).collect()
    }
    /// Folders, which a copy can hold without any file in them.
    pub fn folders(&self) -> usize {
        let folder = |i: &&Item| matches!(i.content, Content::Folder);
        self.items.iter().filter(folder).count()
    }
    pub fn bytes(&self) -> u64 {
        let size = |i: &Item| match i.content {
            Content::File { bytes, .. } => bytes,
            _ => 0,
        };
        self.items.iter().map(size).sum()
    }
}

fn all(dir: &Path) -> PathBuf {
    dir.join("copies")
}
/// Where the copy for one receipt is.
pub fn folder(dir: &Path, id: &str) -> PathBuf {
    all(dir).join(id)
}
pub fn load(dir: &Path, id: &str) -> Result<Option<Saved>> {
    let record = folder(dir, id).join(RECORD);
    if disk::vacant(&record) {
        return Ok(None);
    }
    let saved = disk::read(&record, RECORD_LIMIT)?;
    Ok(Some(serde_json::from_slice(&saved)?))
}
/// The copy for a receipt, when it holds that receipt's worktree. A journal
/// that was deleted and started again can give the number to another one.
pub fn of(dir: &Path, r: &Receipt) -> Result<Option<Saved>> {
    let Some(saved) = load(dir, &r.id)? else {
        return Ok(None);
    };
    Ok(saved.from(&r.tree)?.then_some(saved))
}
/// Whether a worktree came back without all of its local files. Their copy goes
/// once they're all back, so one that is there or can't be read says so.
pub fn unfinished(dir: &Path, r: &Receipt) -> bool {
    r.phase == Phase::Restored && !matches!(of(dir, r), Ok(None))
}
/// Whether a scheduled cleanup put a worktree back without all of its local
/// files. It stays open, and keeps the worktree and the copy, until they're all
/// back or a person decides.
pub fn partly_back(dir: &Path, r: &Receipt) -> bool {
    r.partly_back() && !matches!(of(dir, r), Ok(None))
}
/// The copies, each by its receipt's ID.
#[derive(Default)]
pub struct Listing {
    pub kept: Vec<(String, Saved)>,
    pub unreadable: Vec<String>,
    /// Ones without a record, which nothing removed anything for: a copy stops
    /// before its record, and its record goes first when it's deleted.
    pub unfinished: Vec<String>,
}
pub fn list(dir: &Path) -> Result<Listing> {
    let mut found = Listing::default();
    for id in ids(dir)? {
        match load(dir, &id) {
            Ok(Some(saved)) => found.kept.push((id, saved)),
            Ok(None) => found.unfinished.push(id),
            Err(_) => found.unreadable.push(id),
        }
    }
    Ok(found)
}
pub(crate) fn ids(dir: &Path) -> Result<Vec<String>> {
    if disk::vacant(&all(dir)) {
        return Ok(vec![]);
    }
    let mut ids = vec![];
    // Botmop names each copy after its receipt, and leaves anything else.
    for e in fs::read_dir(all(dir))? {
        let name = e?.file_name().into_string().ok();
        ids.extend(name.filter(|id| journal::receipt_id(id)));
    }
    ids.sort();
    Ok(ids)
}

#[derive(Serialize, Deserialize)]
struct Limit {
    days: u64,
}
pub fn limit(dir: &Path) -> Result<u64> {
    let path = dir.join(LIMIT);
    if disk::vacant(&path) {
        return Ok(DAYS);
    }
    let saved: Limit = serde_json::from_slice(&disk::read(&path, 4096)?)?;
    Ok(saved.days)
}
pub fn set_limit(dir: &Path, days: u64) -> Result<()> {
    ensure!((1..=3650).contains(&days), "choose 1 to 3650 days");
    keep(dir, LIMIT, &Limit { days })
}

/// Whether a build or an install makes this again. The folders Botmop cleans
/// have to pass their own check, so one with someone's file in it doesn't.
/// Any other cache says so with the tag that build tools share.
pub fn rebuilt(t: &Tree, rel: &Path) -> bool {
    let path = t.path.join(rel);
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
        && (artifact::cache_tag(&path.join("CACHEDIR.TAG")).is_ok()
            || Kind::at(rel).is_some_and(|kind| artifact::verify(t, rel, kind).is_ok()))
}

/// The package that `pnpm patch` put in this folder for someone to edit, such as
/// `vue@3.5.22` or `@vue/shared@3.5.22`.
pub(crate) fn patch(rel: &Path) -> Option<PathBuf> {
    let mut parts = rel.iter().skip_while(|p| *p != "node_modules").skip(1);
    if parts.next()? != PATCHES {
        return None;
    }
    let package: PathBuf = parts.collect();
    let scoped = package.to_str()?.starts_with('@');
    (package.iter().count() == 1 + usize::from(scoped)).then_some(package)
}

/// Whether this is where Yarn unpacks a package that someone asked for with
/// `yarn unplug`, to look at it or edit it. Yarn otherwise reads packages from
/// their archives, and leaves one it unpacked as it is.
pub(crate) fn unplugged(rel: &Path) -> bool {
    rel.ancestors().any(|p| p.ends_with(".yarn/unplugged"))
}
/// Whether this folder is an install, and not a part of one.
pub(crate) fn install(rel: &Path) -> bool {
    let mut around = rel.iter().rev().skip(1);
    rel.ends_with("node_modules") && !around.any(|part| part == "node_modules")
}
/// What Git doesn't have in a worktree, so that a removal deletes it for good.
pub(crate) struct Untracked(BTreeSet<PathBuf>);
impl Untracked {
    pub(crate) fn of(t: &Tree) -> Result<Self> {
        Ok(Self(t.untracked()?.into_iter().collect()))
    }
    pub(crate) fn has(&self, rel: &Path) -> bool {
        rel.ancestors().any(|p| self.0.contains(p))
    }
    /// Whether a copy can leave out some of this install that a removal deletes.
    /// What was `found` in it then has only what a removal deletes. Git can have
    /// a whole install that a project keeps for its tests, or one package that
    /// someone changed and committed.
    pub(crate) fn takes(&self, install: &Path, found: &mut Vec<Entry>) -> bool {
        // A copy has all that Yarn unplugged.
        if unplugged(install) {
            found.clear();
            return false;
        }
        if self.has(install) {
            return true;
        }
        found.retain(|e| self.has(&install.join(&e.relative)));
        // Of the rest, the copy leaves out only these.
        found.iter().any(|e| {
            let mut around = e.relative.iter().rev().skip(1);
            around.any(|part| part == "node_modules")
        })
    }
}
/// The files and links in an install.
pub(crate) fn listed(install: &Path) -> Result<Vec<Entry>> {
    let mut found = vec![];
    for e in walkdir::WalkDir::new(install).sort_by_file_name() {
        let e = e?;
        if e.file_type().is_file() || e.file_type().is_symlink() {
            let below = e.path().strip_prefix(install)?;
            found.push(Entry::at(e.path(), below, &e.metadata()?)?);
        }
    }
    Ok(found)
}
/// The installs in this folder, which can be one, or a part of one that Git has
/// the rest of.
fn installs(t: &Tree, rel: &Path) -> Result<BTreeSet<PathBuf>> {
    let around = rel.ancestors().find(|p| install(p));
    let mut found: BTreeSet<_> = around.map(Path::to_owned).into_iter().collect();
    let walk = walkdir::WalkDir::new(t.path.join(rel));
    let mut walk = walk.follow_root_links(false).into_iter();
    while let Some(e) = walk.next() {
        let folder = e.ok().filter(|e| e.file_type().is_dir());
        let Some(folder) = folder.filter(|e| e.file_name() == "node_modules") else {
            continue;
        };
        walk.skip_current_dir();
        let rel = folder.path().strip_prefix(&t.path)?;
        let whole = rel.ancestors().find(|p| install(p));
        found.extend(whole.map(Path::to_owned));
    }
    Ok(found)
}
/// What may be someone's own in an install: packages they changed, and what they
/// put beside the packages. Also whether something else may be.
fn own(t: &Tree, untracked: &Untracked, install: &Path) -> Result<(Vec<PathBuf>, bool)> {
    let mut entries = listed(&t.path.join(install))?;
    let takes = untracked.takes(install, &mut entries);
    let found = artifact::own(t, install, &entries, true);
    let mut places: Vec<_> = found.own.into_iter().map(|own| own.place).collect();
    let patches = install.join(PATCHES);
    if !disk::vacant(&t.path.join(&patches)) {
        places.push(patches);
    }
    Ok((places, takes && found.unsure))
}

/// The folders that say they are a cache, among files that a rule takes along.
/// A copy leaves these out, so the tag has to be the recorded one, not one
/// that a program just wrote. Nothing makes a log or a test report in one
/// again, so everything around those is listed instead of the folder.
pub fn caches(t: &Tree, found: &Manifest) -> BTreeSet<PathBuf> {
    let recorded = |e: &disk::Entry, text: &[u8]| {
        artifact::tags_cache(text) && blake3::hash(text).to_hex().as_str() == e.digest
    };
    let tagged = found.entries.iter().filter(|e| {
        e.relative.ends_with("CACHEDIR.TAG")
            && disk::read(&t.path.join(&e.relative), 8192).is_ok_and(|text| recorded(e, &text))
    });
    let folders = tagged.filter_map(|e| e.relative.parent());
    let mut out = BTreeSet::new();
    for folder in folders.filter(|p| !p.as_os_str().is_empty()) {
        let inside = || {
            found
                .entries
                .iter()
                .filter(|e| e.relative.starts_with(folder))
        };
        let kept: BTreeSet<&Path> = inside()
            .filter(|e| !e.directory && reported(folder, &e.relative))
            .flat_map(|e| e.relative.ancestors())
            .collect();
        if kept.is_empty() {
            out.insert(folder.to_path_buf());
            continue;
        }
        let others = inside().filter(|e| !kept.contains(e.relative.as_path()));
        out.extend(others.map(|e| e.relative.clone()));
    }
    out
}
/// Whether something in this folder has the name of a log or a test report.
fn reported(folder: &Path, rel: &Path) -> bool {
    let below = rel.strip_prefix(folder).unwrap_or(rel);
    below.iter().any(|part| artifact::report(Path::new(part)))
}
/// Nothing else has these files, so the copy has to hold the very version that
/// goes. A program can write to one while Botmop copies it, and then put the
/// earlier contents and time back.
pub fn complete(saved: Option<&Saved>, found: &Manifest, caches: &BTreeSet<PathBuf>) -> Result<()> {
    let items = saved.iter().flat_map(|s| &s.items);
    let items: BTreeMap<_, _> = items.map(|i| (i.path.as_path(), &i.content)).collect();
    for e in found.entries.iter().filter(|e| !e.directory) {
        let same = match items.get(e.relative.as_path()) {
            Some(Content::File { digest, .. }) => e.link.is_none() && *digest == e.digest,
            Some(Content::Link(to)) => e.link.as_ref() == Some(to),
            Some(Content::Folder) => false,
            None => e.relative.ancestors().any(|p| caches.contains(p)),
        };
        ensure!(same, "copy_incomplete");
    }
    Ok(())
}

/// The first of these places in the worktree that has something which neither the
/// copy nor Git does.
pub(crate) fn lacking<'a>(
    saved: Option<&Saved>,
    t: &Tree,
    places: &'a [PathBuf],
) -> Result<Option<&'a Path>> {
    let items = saved.iter().flat_map(|s| &s.items);
    let copied: BTreeSet<_> = items.map(|i| i.path.as_path()).collect();
    let untracked = Untracked::of(t)?;
    for place in places {
        for e in walkdir::WalkDir::new(t.path.join(place)) {
            let e = e?;
            let kind = e.file_type();
            // A socket or a pipe holds nothing, so the copy leaves it out.
            let holds = kind.is_dir() || kind.is_file() || kind.is_symlink();
            let rel = e.path().strip_prefix(&t.path)?;
            if holds && !copied.contains(rel) && untracked.has(rel) {
                return Ok(Some(place));
            }
        }
    }
    Ok(None)
}

/// What came of a copy.
#[derive(Debug)]
pub struct Copied {
    /// None when there was nothing to keep.
    pub saved: Option<Saved>,
    /// The installs that can hold something of someone's own that it left out.
    pub unsure: Vec<PathBuf>,
}
/// Copy what Git doesn't have and nothing can rebuild. Nothing may be removed
/// before this succeeds. `way` comes before each file and can end this. Whatever
/// ends it, nothing was removed, so what was copied until then goes.
pub fn save(
    dir: &Path,
    id: &str,
    t: &Tree,
    rebuilt: &dyn Fn(&Path) -> bool,
    now: u64,
    way: &mut dyn FnMut() -> Result<()>,
) -> Result<Copied> {
    let to = folder(dir, id);
    // A removal that stopped before it began can leave a copy of files that
    // this worktree still has. Any other copy may be the last one.
    if let Some(left) = load(dir, id)? {
        ensure!(
            left.from(t)?,
            "{} has a copy from another worktree. Move it somewhere else first",
            to.display()
        );
        // So may one that a restore began to put back, which a journal that
        // was started again can give this number.
        ensure!(
            left.restored.is_none(),
            "{} has local files that a restore didn't finish putting back. Move it somewhere else first",
            to.display()
        );
    }
    remove(dir, id)?;
    let result = copy(dir, id, t, rebuilt, now, way);
    if result.is_err() {
        // One that can't go now goes when it's too old.
        remove(dir, id).ok();
    }
    result
}
fn copy(
    dir: &Path,
    id: &str,
    t: &Tree,
    rebuilt: &dyn Fn(&Path) -> bool,
    now: u64,
    way: &mut dyn FnMut() -> Result<()>,
) -> Result<Copied> {
    let worktree = t.itself()?;
    let to = folder(dir, id);
    let mut items = vec![];
    let mut skipped = vec![];
    for top in t.untracked()? {
        gather(t, &top, &mut items, &mut |rel, m| {
            // Every package manager fills this folder again, except for what
            // someone changed or added in it. A link to another
            // checkout's folder has none of this worktree's, but one inside an
            // install can be part of what someone added. Yarn puts each
            // package it unplugs below a folder with the same name.
            let again = !unplugged(rel) && (rel.ends_with("node_modules") || rebuilt(rel));
            if again && (m.is_dir() || rel.ancestors().skip(1).any(install)) {
                skipped.push(rel.to_owned());
            }
            again
        })?;
    }
    // Nothing makes any part of those again. A restore needs the folders that
    // lead to them too, because Git doesn't have those.
    let untracked = Untracked::of(t)?;
    let mut known = BTreeMap::new();
    for folder in skipped {
        let installs = installs(t, &folder)?;
        for install in &installs {
            if !known.contains_key(install) {
                known.insert(install.clone(), own(t, &untracked, install)?);
            }
        }
        let places = || installs.iter().flat_map(|install| &known[install].0);
        let part = |rel: &Path| places().any(|p| p.starts_with(rel) || rel.starts_with(p));
        if part(&folder) {
            gather(t, &folder, &mut items, &mut |rel, _| !part(rel))?;
        }
    }
    let unsure = known.into_iter().filter(|(_, (_, unsure))| *unsure);
    let unsure = unsure.map(|(install, _)| install).collect();
    let around = around(t, &items)?;
    let mut saved = Saved {
        at: now,
        worktree,
        worktree_at: Some(Folders::of(t)),
        restored: None,
        restored_at: None,
        made: vec![],
        around,
        items,
    };
    // An empty folder can matter too, such as one a program writes into.
    if saved.items.is_empty() {
        let saved = None;
        return Ok(Copied { saved, unsure });
    }
    for item in &mut saved.items {
        way()?;
        let place = to.join(FILES).join(&item.path);
        match &mut item.content {
            Content::Folder => disk::private_folder(&place)?,
            Content::File { digest, .. } => {
                disk::private_folder(place.parent().context("missing parent")?)?;
                *digest = disk::duplicate(&t.path.join(&item.path), &place)
                    .with_context(|| format!("Cannot copy {}", item.path.display()))?;
            }
            // A link is only its target, but the folders that lead to it
            // are synced with the rest.
            Content::Link(_) => disk::private_folder(place.parent().context("missing parent")?)?,
        }
    }
    disk::private_folder(&to)?;
    // Restore and expiry couldn't read a larger record, so nothing may go.
    fits(&saved, RECORD_LIMIT)?;
    journal::store(&to, RECORD, &saved)?;
    // The copy has to outlast a crash before anything goes: each folder in
    // it, the record's name, and the folders that hold the copy.
    let files = to.join(FILES);
    // A copy of links alone has no folder for files yet.
    disk::private_folder(&files)?;
    let mut folders = BTreeSet::from([files.clone()]);
    for item in &saved.items {
        let place = files.join(&item.path);
        if matches!(item.content, Content::Folder) {
            folders.insert(place.clone());
        }
        // Each folder that leads to it holds a name too.
        let above = place.ancestors().skip(1);
        folders.extend(
            above
                .take_while(|a| a.starts_with(&files))
                .map(Path::to_path_buf),
        );
    }
    folders.extend([to.clone(), all(dir), dir.to_path_buf()]);
    for folder in folders {
        way()?;
        ensure!(
            disk::sync_folder(&folder)?,
            "Cannot sync {}",
            folder.display()
        );
    }
    let saved = Some(saved);
    Ok(Copied { saved, unsure })
}
/// Add a file or a folder of the worktree with everything in it, except for what
/// `skip` leaves out.
fn gather(
    t: &Tree,
    top: &Path,
    items: &mut Vec<Item>,
    skip: &mut dyn FnMut(&Path, &fs::Metadata) -> bool,
) -> Result<()> {
    let mut walk = walkdir::WalkDir::new(t.path.join(top))
        .follow_root_links(false)
        .sort_by_file_name()
        .into_iter();
    while let Some(e) = walk.next() {
        let e = e?;
        let (rel, m) = (e.path().strip_prefix(&t.path)?, e.metadata()?);
        // A socket or a pipe that a stopped server left behind holds nothing.
        let holds = m.is_dir() || m.is_file() || m.is_symlink();
        if !holds || skip(rel, &m) {
            if m.is_dir() {
                walk.skip_current_dir();
            }
            continue;
        }
        ensure!(
            disk::valid_path(rel) && m.dev() == t.root_id.dev && m.uid() == disk::uid(),
            "Cannot copy {}",
            rel.display()
        );
        let content = if m.is_dir() {
            Content::Folder
        } else if m.is_symlink() {
            Content::Link(disk::read_link(e.path())?)
        } else {
            Content::File {
                bytes: m.len(),
                digest: String::new(),
            }
        };
        items.push(Item {
            path: rel.into(),
            mode: m.mode() & 0o7777,
            group: Some(m.gid()),
            content,
        });
    }
    Ok(())
}
/// The worktree and each folder above an item that the copy doesn't have.
fn around(t: &Tree, items: &[Item]) -> Result<Vec<Around>> {
    let folder = |i: &&Item| matches!(i.content, Content::Folder);
    let copied: BTreeSet<_> = items
        .iter()
        .filter(folder)
        .map(|i| i.path.as_path())
        .collect();
    let mut found = BTreeMap::new();
    for item in items {
        for above in item.path.ancestors().skip(1) {
            if copied.contains(above) || found.contains_key(above) {
                continue;
            }
            let m = fs::symlink_metadata(place(&t.path, above))?;
            ensure!(m.is_dir(), "Cannot copy {}", item.path.display());
            let (mode, group) = (m.mode() & 0o777, m.gid());
            found.insert(
                above,
                Around {
                    path: above.into(),
                    mode,
                    group,
                },
            );
        }
    }
    Ok(found.into_values().collect())
}
/// Whether the worktree and the folders around the files still give what the
/// copy noted. A restore would bring back the older settings otherwise.
pub fn unchanged(dir: &Path, id: &str, root: &Path) -> Result<()> {
    let Some(saved) = load(dir, id)? else {
        return Ok(());
    };
    for a in &saved.around {
        let place = place(root, &a.path);
        let m = fs::symlink_metadata(&place)?;
        ensure!(
            m.is_dir() && m.mode() & 0o777 == a.mode && m.gid() == a.group,
            "The settings of {} changed after Botmop copied the local files",
            place.display()
        );
    }
    // So do the files and folders it copied. One that already went, such as
    // a copy of the main checkout's settings, has nothing left to change.
    for item in &saved.items {
        if matches!(item.content, Content::Link(_)) {
            continue;
        }
        let place = root.join(&item.path);
        let m = match fs::symlink_metadata(&place) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        ensure!(
            m.mode() & 0o7777 == item.mode && item.group.is_none_or(|g| g == m.gid()),
            "The settings of {} changed after Botmop copied it",
            place.display()
        );
    }
    Ok(())
}
/// Where a path in the worktree is. An empty one is the worktree itself.
fn place(root: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    }
}
/// Whether the record stays readable as restores add to it: the worktree that
/// gets the files, and each folder they make.
fn fits(saved: &Saved, limit: u64) -> Result<()> {
    let mut grown = saved.clone();
    grown.restored = Some(saved.worktree.clone());
    let biggest = disk::Identity {
        dev: u64::MAX,
        ino: u64::MAX,
        born: None,
    };
    let at = disk::Identity {
        born: Some((i64::MIN, i64::MIN)),
        ..biggest.clone()
    };
    grown.restored_at = Some(Folders {
        root: at.clone(),
        admin: at,
    });
    let folders = saved
        .items
        .iter()
        .filter(|i| matches!(i.content, Content::Folder));
    grown.made = folders
        .map(|i| Made {
            path: i.path.clone(),
            folder: biggest.clone(),
        })
        .collect();
    ensure!(
        serde_json::to_vec(&grown)?.len() as u64 <= limit,
        "Too many local files to keep a copy of them"
    );
    Ok(())
}

/// Note the worktree a restore made, which is the only one that may get these
/// files, and give the person the whole time limit again from now.
pub fn hand_to(dir: &Path, id: &str, removed: &Tree, to: &Tree, now: u64) -> Result<()> {
    let (mut saved, recipient) = recipient(dir, id, removed, to)?;
    (saved.at, saved.restored) = (now, Some(recipient));
    saved.restored_at = Some(Folders::of(to));
    keep(&folder(dir, id), RECORD, &saved)
}
/// As `hand_to`, for a worktree that Botmop just made in its private storage.
/// Nobody else can have put that one there, so it can stand in for an earlier
/// one that someone moved or deleted.
pub fn hand_to_new(dir: &Path, id: &str, removed: &Tree, to: &Tree, now: u64) -> Result<()> {
    let mut saved = load(dir, id)?.context("the copy is gone")?;
    ensure!(saved.from(removed)?, "the copy is of another worktree");
    (saved.at, saved.restored) = (now, Some(to.itself()?));
    saved.restored_at = Some(Folders::of(to));
    keep(&folder(dir, id), RECORD, &saved)
}
/// The copy and the name `hand_to` gives it, when that worktree may get it.
/// Nothing changes.
pub fn recipient(dir: &Path, id: &str, removed: &Tree, to: &Tree) -> Result<(Saved, String)> {
    let saved = load(dir, id)?.context("the copy is gone")?;
    ensure!(saved.from(removed)?, "the copy is of another worktree");
    let (recipient, there) = (to.itself()?, Folders::of(to));
    let same = saved.restored_at.as_ref().is_none_or(|at| *at == there);
    ensure!(
        same && saved.restored.as_ref().is_none_or(|was| *was == recipient),
        "{} isn't the worktree Botmop restored. Its local files are in {}",
        to.path.display(),
        folder(dir, id).display()
    );
    Ok((saved, recipient))
}

/// Start the time limit again, because someone is restoring the worktree.
pub fn renew(dir: &Path, id: &str, now: u64) -> Result<()> {
    let mut saved = load(dir, id)?.context("the copy is gone")?;
    saved.at = now;
    keep(&folder(dir, id), RECORD, &saved)
}

/// Write it so that the disk keeps it even if the computer stops.
fn keep(to: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    journal::store(to, name, value)?;
    ensure!(disk::sync_folder(to)?, "Cannot sync {}", to.display());
    Ok(())
}

/// Put the files back into a worktree that was just restored, without changing
/// any that are there. The copy goes once the worktree has everything in it
/// and the disk is sure to keep it. Returns how many files were missing.
pub fn put_back(dir: &Path, id: &str, root: &Path) -> Result<usize> {
    put_back_into(dir, id, root, &disk::identity(root)?)
}
/// As `put_back`, only while `root` is the folder `into` names. That folder stays
/// open, and every look and every change goes through it. Botmop looks again
/// before each file, so when another folder takes its place, that one gets
/// nothing, this stops and the copy stays.
pub fn put_back_into(dir: &Path, id: &str, root: &Path, into: &disk::Identity) -> Result<usize> {
    replay(dir, id, root, into, &mut |_| ())
}
/// `at` comes right before each item goes back, which is when a test changes
/// things.
fn replay(
    dir: &Path,
    id: &str,
    root: &Path,
    into: &disk::Identity,
    at: &mut dyn FnMut(&Path),
) -> Result<usize> {
    let still = || -> Result<()> {
        ensure!(
            disk::identity(root)? == *into,
            "another folder took the place of {}",
            root.display()
        );
        Ok(())
    };
    let Some(mut saved) = load(dir, id)? else {
        return Ok(0);
    };
    still()?;
    let held = Held::open(root, into)?;
    fold(dir, id, &mut saved)?;
    // Before any file is back, nobody may get further into the worktree than
    // the folders around the files let them before.
    for a in &saved.around {
        if !held.vacant(&a.path) {
            held.at(&a.path)?.narrow(a.mode, a.group)?;
        }
    }
    let mut pass = Pass::default();
    let mut each = |path: &Path| {
        still()?;
        at(path);
        Ok(())
    };
    let walked = pass.walk(&folder(dir, id), &saved, &held, &mut each);
    // A folder can refuse new files, so its own settings come last. If this
    // stopped partway, a folder that can't refuse them gets them already. The
    // record keeps every folder a restore made for the one that finishes.
    let done = walked.is_ok() && pass.other == 0;
    let ended = (|| -> Result<bool> {
        let mut synced = true;
        if done {
            // A file that matches the copy may have been written just now by
            // another program, and the disk has to keep it too.
            for file in &pass.found {
                synced &= held.at(file)?.sync_file()?;
            }
            // The disk has to keep every name before the copy goes, so this
            // comes before any folder gets settings that would keep Botmop from
            // reading it. That is each folder on the way to a file, Git's too,
            // and the worktree's own name, which Git gave it again.
            let above = saved.items.iter().flat_map(|i| i.path.ancestors().skip(1));
            for folder in above.collect::<BTreeSet<_>>() {
                synced &= held.at(folder)?.sync_folder()?;
            }
            synced &= disk::sync_folder(root.parent().context("missing parent")?)?;
        }
        for (Made { path, folder }, mode, group) in pass.made.iter().rev() {
            if done || mode & 0o700 == 0o700 {
                synced &= held.at(path)?.set_mode(folder, *mode, *group)?;
            }
        }
        walked?;
        ensure!(
            pass.other == 0,
            "{} local files there are different",
            pass.other
        );
        // The files have to be in that worktree, and the disk has to keep them.
        // Without that, the copy stays until it's too old.
        synced &= held.flush()?;
        still()?;
        Ok(synced)
    })();
    if let Ok(true) = ended {
        remove(dir, id)?;
    } else {
        // The next restore does this too, if it can't be done now.
        fold(dir, id, &mut saved).ok();
    }
    ended.map(|_| pass.back)
}
/// What one restore found and did.
#[derive(Default)]
struct Pass {
    /// Folders that a restore made, with the settings they get in the end.
    made: Vec<(Made, u32, Option<u32>)>,
    /// Files that were there already and match the copy.
    found: Vec<PathBuf>,
    /// How many files were missing.
    back: usize,
    /// How many entries differ.
    other: usize,
}
impl Pass {
    /// Put back what is missing. `copy` is the folder of the copy, and `each`
    /// comes before every item and can end this.
    fn walk(
        &mut self,
        copy: &Path,
        saved: &Saved,
        held: &Held,
        each: &mut dyn FnMut(&Path) -> Result<()>,
    ) -> Result<()> {
        let earlier: BTreeMap<_, _> = saved.made.iter().map(|m| (&m.path, &m.folder)).collect();
        let mut log = Log::new(copy);
        for item in &saved.items {
            let Item {
                path,
                mode,
                group,
                content,
            } = item;
            each(path)?;
            ensure!(
                disk::valid_path(path) && path.is_relative(),
                "unexpected path in the copy"
            );
            // This also refuses a folder that became a link to somewhere else.
            let place = held.at(path)?;
            let missing = place.vacant();
            let mut own = |folder| {
                let path = path.clone();
                self.made.push((Made { path, folder }, *mode, *group));
            };
            let same = match content {
                Content::Folder if missing => {
                    // The log has the folder before it's in its place, so a
                    // restore that stops right after that still knows it as
                    // Botmop's, and never takes another one for it.
                    let made = place.new_folder(copy, &mut |which| log.add(path, Some(which)));
                    if let Ok(Some(folder)) = made {
                        own(folder);
                        continue;
                    }
                    log.add(path, None)?;
                    made?;
                    // Another program made it first. Then it has to be a
                    // folder, and it stays as it is.
                    self.other += usize::from(place.identity().is_err());
                    continue;
                }
                // That has to be a folder, and not a link to one. One that an
                // earlier restore made gets its settings with the rest.
                Content::Folder => place.identity().is_ok_and(|folder| {
                    if earlier.get(path) == Some(&&folder) {
                        own(folder);
                    }
                    true
                }),
                Content::File { digest, .. } if missing => {
                    let from = copy.join(FILES).join(path);
                    ensure!(disk::digest(&from)? == *digest, "the copy is damaged");
                    place.restore_file(&from, copy, *group)? == *digest
                }
                Content::File { digest, .. } => {
                    let same = place.digest().is_ok_and(|d| d == *digest);
                    if same {
                        self.found.push(path.clone());
                    }
                    same
                }
                Content::Link(to) if missing => {
                    place.new_link(to)?;
                    true
                }
                Content::Link(to) => place.read_link().is_ok_and(|now| now == *to),
            };
            self.back += usize::from(missing);
            self.other += usize::from(!same);
        }
        Ok(())
    }
}
/// Notes the folders of one restore as it makes them.
struct Log {
    copy: PathBuf,
    file: Option<fs::File>,
}
impl Log {
    fn new(copy: &Path) -> Self {
        let copy = copy.to_path_buf();
        Self { copy, file: None }
    }
    fn add(&mut self, path: &Path, folder: Option<&disk::Identity>) -> Result<()> {
        if self.file.is_none() {
            self.file = Some(disk::add_to(&self.copy.join(LOG))?);
            disk::sync_folder(&self.copy)?;
        }
        let (path, folder) = (path.into(), folder.cloned());
        let mut line = serde_json::to_vec(&Note { path, folder })?;
        line.push(b'\n');
        let file = self.file.as_mut().context("the log isn't open")?;
        file.write_all(&line)?;
        disk::sync_soon(file)
    }
}
/// Bring the log of a restore that stopped into the record, once for all of its
/// folders. The log goes when the record has them.
fn fold(dir: &Path, id: &str, saved: &mut Saved) -> Result<()> {
    let to = folder(dir, id);
    let log = to.join(LOG);
    if disk::vacant(&log) {
        return Ok(());
    }
    // One entry for each place, also when it was made again.
    let mut all: BTreeMap<_, _> = saved.made.drain(..).map(|m| (m.path, m.folder)).collect();
    // A line that was cut off says nothing. Its folder never got to its place.
    let text = disk::read(&log, 2 * RECORD_LIMIT)?;
    let lines = text.split(|b| *b == b'\n');
    for Note { path, folder } in lines.filter_map(|line| serde_json::from_slice(line).ok()) {
        match folder {
            Some(folder) => all.insert(path, folder),
            None => all.remove(&path),
        };
    }
    let entry = |(path, folder)| Made { path, folder };
    saved.made = all.into_iter().map(entry).collect();
    keep(&to, RECORD, saved)?;
    disk::unlink(&log)
}

/// Delete one copy for good.
pub fn remove(dir: &Path, id: &str) -> Result<()> {
    let folder = folder(dir, id);
    if disk::vacant(&folder) {
        return Ok(());
    }
    let copy = disk::manifest(&folder)?;
    ensure!(copy.whole(), "unsafe entry in manifest");
    disk::discard(&folder, &copy, &mut || Ok(()))
}
/// Delete the copies that are past the limit. One for a cleanup that hasn't
/// finished stays until a person decides what to do about it.
pub fn expire(dir: &Path, receipts: &[Receipt], now: u64) -> Result<Vec<String>> {
    let days = limit(dir)?;
    let ids = ids(dir)?.into_iter();
    Ok(ids
        .filter_map(|id| expire_one(dir, &id, days, receipts, now))
        .collect())
}
/// Delete one copy if it's past the limit, and say so.
pub(crate) fn expire_one(
    dir: &Path,
    id: &str,
    days: u64,
    receipts: &[Receipt],
    now: u64,
) -> Option<String> {
    let old = match load(dir, id) {
        Ok(Some(saved)) => now.saturating_sub(saved.at) >= days * DAY,
        // It was never finished, so its worktree was never removed.
        Ok(None) => true,
        Err(e) => {
            return Some(format!(
                "{id}  Cannot read the copy of its local files. {e}"
            ));
        }
    };
    // A cleanup that hasn't finished keeps its own copy, but not one that
    // another worktree left under the same number.
    let own = |r: &Receipt| match load(dir, id) {
        Ok(Some(saved)) => r.tree.itself().map_or(true, |o| o == saved.worktree),
        _ => true,
    };
    let open = |r: &Receipt| r.pending() || r.known().is_err();
    if !old || receipts.iter().any(|r| r.id == id && open(r) && own(r)) {
        return None;
    }
    Some(match remove(dir, id) {
        Ok(()) => format!("{id}  Deleted the copy of its local files after {days} days"),
        Err(e) => format!("{id}  Cannot delete the copy of its local files. {e}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_has_to_fit_once_restores_add_to_it() {
        let folder = |k: u32| Item {
            path: PathBuf::from(format!("folder-{k}")),
            mode: 0o700,
            group: None,
            content: Content::Folder,
        };
        let saved = Saved {
            at: 0,
            worktree: crate::id(b"removed"),
            restored: None,
            worktree_at: None,
            restored_at: None,
            made: vec![],
            around: vec![],
            items: (0..20).map(folder).collect(),
        };
        let made = |n: u64| disk::Identity {
            dev: n,
            ino: n,
            born: Some((i64::MIN, i64::MIN)),
        };
        let grown = |n: u64| Saved {
            restored: Some(crate::id(b"restored")),
            restored_at: Some(Folders {
                root: made(n),
                admin: made(n),
            }),
            made: (saved.items.iter())
                .map(|i| Made {
                    path: i.path.clone(),
                    folder: made(n).numbers(),
                })
                .collect(),
            ..saved.clone()
        };
        let size = |s: &Saved| serde_json::to_vec(s).unwrap().len() as u64;
        // It fits as it is, but not with what restores add.
        assert!(fits(&saved, size(&saved)).is_err());
        assert!(fits(&saved, size(&grown(1 << 40)) - 1).is_err());
        assert!(fits(&saved, size(&grown(u64::MAX))).is_ok());
    }
    const ID: &str = "R000001";
    /// A copy with a file, a folder that holds a file and a folder, and a link,
    /// and an empty folder to put them back into.
    #[allow(clippy::disallowed_methods)]
    fn copy() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = crate::disposable::folder().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let (dir, root) = (base.join("state"), base.join("worktree"));
        let files = folder(&dir, ID).join(FILES);
        disk::private_folder(&files.join("data/empty")).unwrap();
        disk::private_folder(&root).unwrap();
        let file = |text: &str| Content::File {
            bytes: text.len() as u64,
            digest: blake3::hash(text.as_bytes()).to_hex().to_string(),
        };
        let items = [
            (".env", 0o600, file("TOKEN=hunter2")),
            ("data", 0o750, Content::Folder),
            ("data/app.sqlite", 0o600, file("rows")),
            ("data/empty", 0o755, Content::Folder),
            ("shared", 0o777, Content::Link("/nowhere/shared".into())),
        ];
        fs::write(files.join(".env"), "TOKEN=hunter2").unwrap();
        fs::write(files.join("data/app.sqlite"), "rows").unwrap();
        let item = |(path, mode, content): (&str, u32, Content)| Item {
            path: path.into(),
            mode,
            group: Some(fs::metadata(&root).unwrap().gid()),
            content,
        };
        let saved = Saved {
            at: 0,
            worktree: crate::id(b"removed"),
            restored: Some(crate::id(b"restored")),
            worktree_at: None,
            restored_at: None,
            made: vec![],
            around: vec![],
            items: items.map(item).into(),
        };
        keep(&folder(&dir, ID), RECORD, &saved).unwrap();
        (tmp, dir, root)
    }
    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_worktree_swapped_in_partway_gets_none_of_the_files() {
        for swapped in [".env", "data", "data/app.sqlite", "data/empty", "shared"] {
            let (_tmp, dir, root) = copy();
            let into = disk::identity(&root).unwrap();
            let moved = root.with_file_name("moved");
            // After Botmop checked that the worktree is the right one, and
            // before it puts this back.
            let mut swap = |at: &Path| {
                if at == Path::new(swapped) {
                    fs::rename(&root, &moved).unwrap();
                    disk::private_folder(&root.join("data")).unwrap();
                }
            };
            let e = replay(&dir, ID, &root, &into, &mut swap).unwrap_err();
            assert!(e.to_string().contains("another folder took"), "{e}");
            let mut inside = walkdir::WalkDir::new(&root).min_depth(1).into_iter();
            let data = inside.next().unwrap().unwrap();
            assert_eq!(data.path(), root.join("data"), "{swapped}");
            assert_eq!(mode(data.path()), 0o700);
            assert!(inside.next().is_none(), "{swapped}");
            // What was on its way went into the worktree that Botmop checked.
            assert!(!disk::vacant(&moved.join(swapped)), "{swapped}");
            let kept = folder(&dir, ID).join(FILES);
            assert!(kept.join(".env").is_file() && kept.join("data/app.sqlite").is_file());

            // Once the right one is back, the restore finishes.
            fs::rename(&root, root.with_file_name("other")).unwrap();
            fs::rename(&moved, &root).unwrap();
            put_back_into(&dir, ID, &root, &into).unwrap();
            assert_eq!(fs::read(root.join("data/app.sqlite")).unwrap(), b"rows");
            assert_eq!(mode(&root.join("data")), 0o750, "{swapped}");
            assert_eq!(mode(&root.join("data/empty")), 0o755, "{swapped}");
            assert!(disk::vacant(&folder(&dir, ID)));
        }
    }
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_folder_made_just_before_a_stop_gets_its_settings() {
        let (_tmp, dir, root) = copy();
        let to = folder(&dir, ID);
        let held = Held::open(&root, &disk::identity(&root).unwrap()).unwrap();
        let mut log = Log::new(&to);
        let data = Path::new("data");
        let note = &mut |which: &_| {
            // The log has it before it's in its place.
            assert!(disk::vacant(&root.join(data)));
            log.add(data, Some(which))
        };
        let made = held.at(data).unwrap().new_folder(&to, note).unwrap();
        assert_eq!(made, Some(disk::identity(&root.join(data)).unwrap()));
        assert_eq!(mode(&root.join(data)), 0o700);
        // Botmop stopped there, in the middle of its next line.
        let cut = br#"{"path":"data/empty","folder":{"dev":1,"#;
        log.file.as_mut().unwrap().write_all(cut).unwrap();

        assert_eq!(put_back(&dir, ID, &root).unwrap(), 3);
        assert_eq!(mode(&root.join(data)), 0o750);
        assert_eq!(mode(&root.join("data/empty")), 0o755);
        assert!(root.join("data/app.sqlite").is_file());
        assert!(disk::vacant(&to));
    }
    /// Another program makes the folder, as private as Botmop makes its own.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_folder_that_something_else_made_keeps_its_settings() {
        // Botmop stopped after it noted its own folder and before that one was
        // in its place.
        let (_tmp, dir, root) = copy();
        let to = folder(&dir, ID);
        let waiting = to.join("waiting");
        disk::private_folder(&waiting).unwrap();
        let mut log = Log::new(&to);
        let which = disk::identity(&waiting).unwrap();
        log.add(Path::new("data"), Some(&which)).unwrap();
        disk::private_folder(&root.join("data")).unwrap();
        put_back(&dir, ID, &root).unwrap();
        assert_eq!(mode(&root.join("data")), 0o700);
        assert_eq!(mode(&root.join("data/empty")), 0o755);
        assert!(root.join("data/app.sqlite").is_file());
        assert!(disk::vacant(&to));

        // Or it was there just before Botmop's own.
        let (_tmp, dir, root) = copy();
        let to = folder(&dir, ID);
        let held = Held::open(&root, &disk::identity(&root).unwrap()).unwrap();
        let data = held.at(Path::new("data")).unwrap();
        let mut first = None;
        let note = &mut |_: &_| {
            disk::private_folder(&root.join("data"))?;
            first = Some(disk::identity(&root.join("data"))?);
            Ok(())
        };
        assert_eq!(data.new_folder(&to, note).unwrap(), None);
        assert_eq!(data.identity().unwrap(), first.unwrap());
        // Nothing is left of Botmop's own.
        assert_eq!(fs::read_dir(&to).unwrap().count(), 2);
    }
}
