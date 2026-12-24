//! Copies of the files that only a removed worktree had, such as `.env` or a
//! local database. Git can't bring those back. Each removal has a private
//! folder with a record beside the files. The journal doesn't mention it,
//! because an earlier Botmop would drop that and leave the copy forever.
use crate::{
    artifact::{self, Kind},
    disk::{self, Manifest},
    git::Tree,
    journal::{self, Phase, Receipt},
    policy::DAY,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// How long a copy stays unless a person chose another time.
pub const DAYS: u64 = 30;
const LIMIT: &str = "copies.json";
const RECORD: &str = "record.json";
/// The largest record that restore and expiry read.
const RECORD_LIMIT: u64 = 256 * 1024 * 1024;
const FILES: &str = "files";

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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    /// When it was made, or when a restore last began to use it.
    pub at: u64,
    /// Tells the worktree apart from any other, also after it moved.
    worktree: String,
    /// The worktree that a restore made from the commit, which gets the files.
    #[serde(default)]
    restored: Option<String>,
    /// Folders that a restore which stopped partway made, whose own settings
    /// would refuse new files. The restore that finishes gives them those.
    #[serde(default)]
    made: Vec<Made>,
    #[serde(default)]
    around: Vec<Around>,
    items: Vec<Item>,
}
impl Saved {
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
    Ok((saved.worktree == owner(&r.tree)?).then_some(saved))
}
/// Whether a worktree came back without all of its local files. Their copy goes
/// once they're all back, so one that is there or can't be read says so.
pub fn unfinished(dir: &Path, r: &Receipt) -> bool {
    r.phase == Phase::Restored && !matches!(of(dir, r), Ok(None))
}
/// Tells the worktree apart from any other, also after it moved.
fn owner(t: &Tree) -> Result<String> {
    Ok(crate::id(&serde_json::to_vec(&(&t.admin_id, &t.root_id))?))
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

/// Copy what Git doesn't have and nothing can rebuild. Nothing may be removed
/// before this succeeds. Returns None when there is nothing to keep. `way` comes
/// before each file and can end this. Then nothing was removed, so what was
/// copied until then goes.
pub fn save(
    dir: &Path,
    id: &str,
    t: &Tree,
    rebuilt: &dyn Fn(&Path) -> bool,
    now: u64,
    way: &mut dyn FnMut() -> Result<()>,
) -> Result<Option<Saved>> {
    let result = copy(dir, id, t, rebuilt, now, way);
    if matches!(&result, Err(e) if e.to_string() == journal::BROUGHT_BACK) {
        remove(dir, id)?;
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
) -> Result<Option<Saved>> {
    let worktree = owner(t)?;
    let to = folder(dir, id);
    // A removal that stopped before it began can leave a copy of files that
    // this worktree still has. Any other copy may be the last one.
    if let Some(left) = load(dir, id)? {
        ensure!(
            left.worktree == worktree,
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
    let mut items = vec![];
    for top in t.untracked()? {
        let mut walk = walkdir::WalkDir::new(t.path.join(top))
            .follow_root_links(false)
            .sort_by_file_name()
            .into_iter();
        while let Some(e) = walk.next() {
            let e = e?;
            let (rel, m) = (e.path().strip_prefix(&t.path)?, e.metadata()?);
            // Every package manager fills this folder again. A socket or a pipe
            // that a stopped server left behind holds nothing.
            let holds = m.is_dir() || m.is_file() || m.is_symlink();
            if !holds || rel.ends_with("node_modules") || rebuilt(rel) {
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
    }
    let around = around(t, &items)?;
    let mut saved = Saved {
        at: now,
        worktree,
        restored: None,
        made: vec![],
        around,
        items,
    };
    // An empty folder can matter too, such as one a program writes into.
    if saved.items.is_empty() {
        return Ok(None);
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
    if let Err(e) = fits(&saved, RECORD_LIMIT) {
        remove(dir, id)?;
        return Err(e);
    }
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
    Ok(Some(saved))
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
    };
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
    keep(&folder(dir, id), RECORD, &saved)
}
/// The copy and the name `hand_to` gives it, when that worktree may get it.
/// Nothing changes.
pub fn recipient(dir: &Path, id: &str, removed: &Tree, to: &Tree) -> Result<(Saved, String)> {
    let saved = load(dir, id)?.context("the copy is gone")?;
    ensure!(
        saved.worktree == owner(removed)?,
        "the copy is of another worktree"
    );
    let recipient = owner(to)?;
    ensure!(
        saved.restored.as_ref().is_none_or(|was| *was == recipient),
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
/// As `put_back`, only while `root` is the folder `into` names. Botmop looks
/// again before each file, so another folder put in its place gets no more,
/// and the copy stays.
pub fn put_back_into(dir: &Path, id: &str, root: &Path, into: &disk::Identity) -> Result<usize> {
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
    // Before any file is back, nobody may get further into the worktree than
    // the folders around the files let them before.
    for a in &saved.around {
        let place = place(root, &a.path);
        if !disk::vacant(&place) {
            disk::narrow(&place, a.mode, a.group)?;
        }
    }
    let (mut made, mut found) = (vec![], vec![]);
    let (walked, back) = replay(dir, id, root, &mut saved, &mut made, &mut found, &still);
    // A folder can refuse new files, so its own settings come last. If this
    // stopped partway, a folder that can't refuse them gets them already. The
    // record keeps every folder a restore made for the one that finishes.
    let done = walked.as_ref().is_ok_and(|other| *other == 0);
    let mut synced = true;
    if done {
        // A file that matches the copy may have been written just now by
        // another program, and the disk has to keep it too.
        for file in &found {
            synced &= disk::sync_file(file)?;
        }
        // The disk has to keep every name before the copy goes, so this comes
        // before any folder gets settings that would keep Botmop from reading it.
        // That is each folder on the way to a file, Git's too, and the worktree's
        // own name, which Git gave it again.
        let mut folders = BTreeSet::new();
        for item in &saved.items {
            let place = root.join(&item.path);
            let above = place.ancestors().skip(1);
            folders.extend(
                above
                    .take_while(|a| a.starts_with(root))
                    .map(Path::to_path_buf),
            );
        }
        folders.extend(root.parent().map(Path::to_path_buf));
        for folder in folders {
            synced &= disk::sync_folder(&folder)?;
        }
    }
    for (Made { path, folder }, mode, group) in made.into_iter().rev() {
        if done || mode & 0o700 == 0o700 {
            synced &= disk::set_mode(&root.join(path), &folder, mode, group)?;
        }
    }
    let other = walked?;
    ensure!(other == 0, "{other} local files there are different");
    // The files have to be in that worktree, and the disk has to keep them.
    // Without that, the copy stays until it's too old.
    still()?;
    if synced {
        remove(dir, id)?;
    }
    Ok(back)
}
/// Returns how many entries differ, and how many files were missing. `found`
/// gets each file that was there already and matches the copy. `still` says
/// whether the worktree is the same one.
fn replay(
    dir: &Path,
    id: &str,
    root: &Path,
    saved: &mut Saved,
    made: &mut Vec<(Made, u32, Option<u32>)>,
    found: &mut Vec<PathBuf>,
    still: &dyn Fn() -> Result<()>,
) -> (Result<usize>, usize) {
    let mut back = 0;
    let walked = (|| -> Result<usize> {
        let mut other = 0;
        for k in 0..saved.items.len() {
            still()?;
            // A copy, so that the record can change on the way.
            let item = saved.items[k].clone();
            let Item {
                path,
                mode,
                group,
                content,
            } = &item;
            ensure!(
                disk::valid_path(path) && path.is_relative(),
                "unexpected path in the copy"
            );
            let place = root.join(path);
            // This also refuses a folder that became a link to somewhere else.
            disk::identity(place.parent().context("missing parent")?)?;
            let missing = disk::vacant(&place);
            let same = match content {
                Content::Folder if missing => {
                    if let Some(which) = disk::new_folder(&place)? {
                        // Before anything can stop this restore.
                        let new = Made {
                            path: path.clone(),
                            folder: which,
                        };
                        // One for each place, also when it's made again.
                        saved.made.retain(|m| m.path != *path);
                        saved.made.push(new.clone());
                        journal::store(&folder(dir, id), RECORD, saved)?;
                        made.push((new, *mode, *group));
                    } else {
                        // Another program made it first. Then it has to be a
                        // folder, and it stays as it is.
                        other += usize::from(disk::identity(&place).is_err());
                    }
                    continue;
                }
                // That has to be a folder, and not a link to one. One that an
                // earlier restore made gets its settings with the rest.
                Content::Folder => disk::identity(&place).is_ok_and(|folder| {
                    let earlier = Made {
                        path: path.clone(),
                        folder,
                    };
                    if saved.made.contains(&earlier) {
                        made.push((earlier, *mode, *group));
                    }
                    true
                }),
                Content::File { digest, .. } if missing => {
                    let from = folder(dir, id).join(FILES).join(path);
                    ensure!(disk::digest(&from)? == *digest, "the copy is damaged");
                    disk::restore_file(&from, &place, &folder(dir, id), *group)? == *digest
                }
                Content::File { digest, .. } => {
                    let same = disk::digest(&place).is_ok_and(|d| d == *digest);
                    if same {
                        found.push(place.clone());
                    }
                    same
                }
                Content::Link(to) if missing => {
                    std::os::unix::fs::symlink(to, &place)?;
                    true
                }
                Content::Link(to) => disk::read_link(&place).is_ok_and(|now| now == *to),
            };
            back += usize::from(missing);
            other += usize::from(!same);
        }
        Ok(other)
    })();
    (walked, back)
}

/// Delete one copy for good.
pub fn remove(dir: &Path, id: &str) -> Result<()> {
    let folder = folder(dir, id);
    if disk::vacant(&folder) {
        return Ok(());
    }
    disk::discard(&folder, &disk::manifest(&folder)?, &mut || Ok(()))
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
        Ok(Some(saved)) => owner(&r.tree).map_or(true, |o| o == saved.worktree),
        _ => true,
    };
    if !old || receipts.iter().any(|r| r.id == id && r.pending() && own(r)) {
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
            made: vec![],
            around: vec![],
            items: (0..20).map(folder).collect(),
        };
        let grown = |n: u64| Saved {
            restored: Some(crate::id(b"restored")),
            made: (saved.items.iter())
                .map(|i| Made {
                    path: i.path.clone(),
                    folder: disk::Identity { dev: n, ino: n },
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
}
