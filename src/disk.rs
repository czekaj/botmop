//! Disk accounting and the only primitives that can discard output files.
//! Keep directory descriptors pinned across a rename or unlink.
use crate::progress;
use anyhow::{Context, Result, ensure};
use rustix::fs::{self as at, AtFlags, Mode, OFlags, RenameFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata, Permissions},
    io::Read,
    os::unix::{
        ffi::OsStringExt,
        fs::{DirBuilderExt, DirEntryExt, MetadataExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

pub fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Which file or folder something is, whatever its name.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
    /// When it was made, for a folder on Linux, which can give the numbers of
    /// a deleted folder to the next one. Nothing where the disk doesn't say,
    /// and in what versions up to 0.3.20 noted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub born: Option<Time>,
}
/// The numbers decide where either side doesn't know when it was made.
impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        let made = self.born.zip(other.born);
        self.dev == other.dev && self.ino == other.ino && made.is_none_or(|(a, b)| a == b)
    }
}
impl Eq for Identity {}
impl Identity {
    /// Only the numbers, as every earlier version noted them. Digests that
    /// have to stay the same after an update use these. So does a folder that
    /// people keep using: in a container, the first change to one that came
    /// with the image makes it again with the same number.
    pub fn numbers(&self) -> Self {
        Self {
            born: None,
            ..*self
        }
    }
}
impl From<&Metadata> for Identity {
    fn from(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            born: None,
        }
    }
}

/// When a folder last changed, as precisely as the disk records it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stamp {
    mtime: (i64, i64),
    ctime: (i64, i64),
}
impl From<&Metadata> for Stamp {
    fn from(m: &Metadata) -> Self {
        Self {
            mtime: written(m),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
    }
}
/// A time in seconds, and in nanoseconds within the last one. A tool writes
/// many files in one second, so seconds alone can't tell which came last. Some
/// disks keep only the seconds.
pub type Time = (i64, i64);
/// When a file was last written, or a folder last got or lost an entry.
pub fn written(m: &Metadata) -> Time {
    (m.mtime(), m.mtime_nsec())
}
pub fn latest(m: &Metadata) -> u64 {
    m.mtime().max(m.ctime()).max(0) as u64
}
/// Whether a file of a worktree can be one that pnpm's store has too. Each
/// checkout that installs it then moves its change time, which says nothing
/// about this worktree. Its write time still does. Only a look at the whole
/// worktree tells whether one of its names is elsewhere, as `CheckoutStamp`
/// does.
pub(crate) fn stored(rel: &Path, m: &Metadata) -> bool {
    m.is_file() && m.nlink() > 1 && rel.iter().any(|part| part == "node_modules")
}

pub fn identity(path: &Path) -> Result<Identity> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_dir() && m.uid() == uid() && path.canonicalize()? == path,
        "directory changed or has a different owner"
    );
    Ok(Identity {
        born: born(path, &m),
        ..(&m).into()
    })
}
/// When a folder was made. The standard library can't say so in the programs
/// that Botmop publishes for Linux, so this asks the system itself.
#[cfg(target_os = "linux")]
fn born(path: &Path, m: &Metadata) -> Option<Time> {
    let asked = at::StatxFlags::INO | at::StatxFlags::BTIME;
    let found = at::statx(at::CWD, path, AtFlags::SYMLINK_NOFOLLOW, asked).ok()?;
    let given = at::StatxFlags::from_bits_retain(found.stx_mask).contains(asked);
    let time = (found.stx_btime.tv_sec, found.stx_btime.tv_nsec.into());
    (given && found.stx_ino == m.ino()).then_some(time)
}
/// Other systems don't give a number again, and on macOS an older write time
/// also moves this one back.
#[cfg(not(target_os = "linux"))]
fn born(_: &Path, _: &Metadata) -> Option<Time> {
    None
}

pub fn vacant(path: &Path) -> bool {
    matches!(path.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
}

pub fn valid_path(path: &Path) -> bool {
    path.to_str().is_some_and(|s| crate::safe(s) == s)
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::RootDir))
}

fn parent(path: &Path) -> Result<(File, &OsStr)> {
    ensure!(path.is_absolute() && valid_path(path), "unsafe path");
    let folder = path.parent().context("missing parent")?;
    let dir = enter(File::open("/")?, folder)?;
    Ok((dir, path.file_name().context("missing file name")?))
}
/// Open a folder below `dir` one step at a time, without following a link.
fn enter(mut dir: File, way: &Path) -> Result<File> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::DIRECTORY;
    for part in way.components() {
        if let Component::Normal(name) = part {
            dir = File::from(at::openat(&dir, name, flags, Mode::empty())?);
        }
    }
    Ok(dir)
}
/// Opens the folders of a walk. Going down from the top for each file takes
/// most of the time in a large install, so this stays in the last folder.
pub(crate) struct Walk {
    root: File,
    /// That folder, as a path from the root.
    last: (PathBuf, File),
}
impl Walk {
    pub(crate) fn new(root: &Path) -> Result<Self> {
        let (dir, name) = parent(root)?;
        let root = enter(dir, Path::new(name))?;
        let last = (PathBuf::new(), root.try_clone()?);
        Ok(Self { root, last })
    }
    /// Like `parent`, for a path from the root of the walk.
    fn parent<'a>(&mut self, rel: &'a Path) -> Result<(&File, &'a OsStr)> {
        ensure!(!rel.is_absolute() && valid_path(rel), "unsafe path");
        let folder = rel.parent().context("missing parent")?;
        let (at, dir) = &self.last;
        if at != folder {
            let dir = match folder.strip_prefix(at) {
                Ok(below) => enter(dir.try_clone()?, below)?,
                Err(_) => enter(self.root.try_clone()?, folder)?,
            };
            self.last = (folder.into(), dir);
        }
        let name = rel.file_name().context("missing file name")?;
        Ok((&self.last.1, name))
    }
}

pub fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    whole(regular_file(path)?, limit)
}
/// Open a file for reading only, without following a link on the way.
pub(crate) fn regular_file(path: &Path) -> Result<File> {
    let (dir, name) = parent(path)?;
    regular(&dir, name)
}
fn whole(file: File, limit: u64) -> Result<Vec<u8>> {
    ensure!(file.metadata()?.len() <= limit, "metadata file too large");
    let mut buf = vec![];
    file.take(limit + 1).read_to_end(&mut buf)?;
    ensure!(buf.len() as u64 <= limit, "metadata grew during inspection");
    Ok(buf)
}

fn regular(dir: &File, name: &OsStr) -> Result<File> {
    let f = File::from(at::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    ensure!(f.metadata()?.is_file(), "expected a regular file");
    Ok(f)
}

fn link(dir: &File, name: &OsStr) -> Result<PathBuf> {
    let target = at::readlinkat(dir, name, vec![])?;
    Ok(OsString::from_vec(target.into_bytes()).into())
}
/// Where a link points, exactly as it says. Nothing is followed.
pub fn read_link(path: &Path) -> Result<PathBuf> {
    let (dir, name) = parent(path)?;
    link(&dir, name)
}
/// Work out where a relative link points without following it. Both paths
/// start at the same folder, and a link that leaves that folder has no answer.
pub fn resolve(link: &Path, target: &Path) -> Option<PathBuf> {
    let mut path = link.parent()?.to_owned();
    for part in target.components() {
        match part {
            Component::Normal(name) => path.push(name),
            Component::ParentDir if path.pop() => {}
            Component::CurDir => {}
            _ => return None,
        }
    }
    valid_path(&path).then_some(path)
}

/// Whether a link names its target by the way there from the link, as the
/// links that build tools and package managers make do.
fn relative(to: &Path) -> bool {
    let mut parts = to.components().peekable();
    parts.peek().is_some()
        && parts.all(|c| {
            matches!(
                c,
                Component::Normal(_) | Component::ParentDir | Component::CurDir
            )
        })
}

/// Whether this is right inside `.cache`, by its path from an install. A
/// project's scripts link from there to what several checkouts share, such as
/// a browser download, so a link in this place may lead anywhere. Botmop never
/// opens what it points to and deletes only the link.
pub(crate) fn shortcut(rel: &Path) -> bool {
    rel.parent() == Some(Path::new(".cache"))
}
/// These names from Git, below `root`, as the disk has them. A letter with an
/// accent can be one character or two. On a Mac, Git lists it as one, the disk
/// keeps it as the folder was made, and both names lead to the same folder. A
/// walk finds only the name on the disk.
pub(crate) fn spelled(root: &Path, names: Vec<PathBuf>) -> Vec<PathBuf> {
    if !cfg!(target_os = "macos") {
        return names;
    }
    let ascii = |p: &Path| p.as_os_str().is_ascii();
    // What is in each folder, by its number.
    let mut folders: BTreeMap<PathBuf, BTreeMap<OsString, u64>> = BTreeMap::new();
    let mut spell = |rel: PathBuf| {
        let mut place = PathBuf::new();
        for part in &rel {
            let folder = root.join(&place);
            if ascii(Path::new(part)) {
                place.push(part);
                continue;
            }
            let all = folders.entry(folder.clone()).or_insert_with(|| {
                let all = fs::read_dir(&folder).into_iter().flatten().flatten();
                all.map(|e| (e.file_name(), e.ino())).collect()
            });
            let number = || folder.join(part).symlink_metadata().ok().map(|m| m.ino());
            let own = match all.contains_key(part) {
                true => None,
                false => number(),
            };
            let mut named = all.iter().filter(|(_, number)| Some(**number) == own);
            // Two names of one file say nothing about which one Git meant.
            match (named.next(), named.next()) {
                (Some((name, _)), None) => place.push(name),
                _ => place.push(part),
            }
        }
        place
    };
    let names = names.into_iter();
    names
        .map(|rel| if ascii(&rel) { rel } else { spell(rel) })
        .collect()
}

/// Matches the digest a manifest records for the same contents.
pub fn digest(path: &Path) -> Result<String> {
    let (dir, name) = parent(path)?;
    let file = regular(&dir, name)?;
    let m = file.metadata()?;
    file_digest(file, &m)
}

/// One of several full copies that share disk space on APFS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Shared {
    /// The same for every copy.
    group: (u64, u64),
    member: u64,
    /// How many copies exist, including any that Botmop hasn't seen.
    total: u64,
    bytes: u64,
}
/// Copies that share disk space. Deleting the last one frees it.
#[derive(Clone, Debug, Default)]
pub struct Copies(Vec<Shared>);
impl Copies {
    /// One of the `total` copies of a file that share `bytes`, for a test.
    #[cfg(test)]
    pub(crate) fn one(file: u64, member: u64, total: u64, bytes: u64) -> Self {
        Self(vec![Shared {
            group: (1, file),
            member,
            total,
            bytes,
        }])
    }
    /// The shared space that deleting all of these frees.
    fn freed(&self) -> u64 {
        let mut all = self.0.clone();
        all.sort_unstable();
        all.chunk_by(|a, b| a.group == b.group)
            .filter_map(complete)
            .sum()
    }
    /// The shared space that stays in use until copies elsewhere are deleted.
    pub fn waiting(&self) -> u64 {
        let mut all = self.0.clone();
        all.sort_unstable();
        all.chunk_by(|a, b| a.group == b.group)
            .filter(|group| complete(group).is_none())
            .map(|group| group[0].bytes)
            .sum()
    }
    /// Drop groups with a copy outside these lists, which can never be freed
    /// here. Combine the rest by the lists they are in, so that folders with
    /// many copied files stay quick to compare.
    pub fn compact(lists: &mut [&mut Self]) {
        let mut all = vec![];
        for (i, list) in lists.iter_mut().enumerate() {
            all.extend(std::mem::take(&mut list.0).into_iter().map(|v| (v, i)));
        }
        all.sort_unstable();
        let mut sizes: BTreeMap<Vec<usize>, u64> = BTreeMap::new();
        for group in all.chunk_by(|a, b| a.0.group == b.0.group) {
            let copies: Vec<_> = group.iter().map(|v| v.0).collect();
            if let Some(bytes) = complete(&copies) {
                let mut places: Vec<_> = group.iter().map(|v| v.1).collect();
                places.sort_unstable();
                places.dedup();
                *sizes.entry(places).or_default() += bytes;
            }
        }
        for (n, (places, bytes)) in sizes.into_iter().enumerate() {
            for &i in &places {
                lists[i].0.push(Shared {
                    // No real volume is numbered 0.
                    group: (0, n as u64),
                    member: i as u64,
                    total: places.len() as u64,
                    bytes,
                });
            }
        }
    }
}
/// The space one sorted group shares, if every copy is in it.
fn complete(group: &[Shared]) -> Option<u64> {
    let found = group.chunk_by(|a, b| a.member == b.member).count() as u64;
    let total = group.iter().map(|v| v.total).max()?;
    (found >= total)
        .then(|| group.iter().map(|v| v.bytes).min())
        .flatten()
}
/// The space that deleting several items together frees. Each comes with what
/// deleting it alone frees.
pub fn together<'a>(items: impl IntoIterator<Item = (u64, &'a Copies)>) -> u64 {
    let mut all = Copies::default();
    let mut sum = 0;
    for (alone, copies) in items {
        sum += alone.saturating_sub(copies.freed());
        all.0.extend(&copies.0);
    }
    sum + all.freed()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    pub allocated: u64,
    pub exclusive: u64,
    pub unknown: u64,
    pub files: u64,
    pub shared_links: u64,
    /// Shared with full copies, wherever they are.
    pub shared_copies: u64,
    pub latest: u64,
    #[serde(skip)]
    pub copies: Copies,
    /// What the files hold. Reading all of them takes as long as that.
    #[serde(skip)]
    pub length: u64,
}
impl Usage {
    pub fn add(&mut self, m: &Metadata, space: Option<Space>, changed: u64) {
        self.latest = self.latest.max(changed);
        if !m.is_file() {
            return;
        }
        self.files += 1;
        self.length += m.len();
        let blocks = m.blocks() * 512;
        self.allocated += blocks;
        if m.nlink() > 1 {
            self.shared_links += blocks;
        } else if let Some(space) = space {
            self.exclusive += space.private;
            if let Some((id, total)) = space.copies
                && total > 1
            {
                let bytes = blocks.saturating_sub(space.private);
                self.shared_copies += bytes;
                self.copies.0.push(Shared {
                    group: (m.dev(), id),
                    member: m.ino(),
                    total: total.into(),
                    bytes,
                });
            }
        } else {
            self.unknown += blocks;
        }
    }
    pub fn merge(&mut self, other: &Self) {
        self.allocated += other.allocated;
        self.exclusive += other.exclusive;
        self.unknown += other.unknown;
        self.files += other.files;
        self.length += other.length;
        self.shared_links += other.shared_links;
        self.shared_copies += other.shared_copies;
        self.latest = self.latest.max(other.latest);
        self.copies.0.extend(&other.copies.0);
    }
    pub fn estimate(&self) -> u64 {
        self.exclusive + self.unknown + self.copies.freed()
    }
    /// The space that deleting all of these together frees.
    pub fn together<'a>(all: impl IntoIterator<Item = &'a Self>) -> u64 {
        together(all.into_iter().map(|u| (u.estimate(), &u.copies)))
    }
}

/// How a file uses disk space on APFS.
#[derive(Clone, Copy, Debug)]
pub struct Space {
    /// What deleting only this file frees.
    pub private: u64,
    /// An ID that full copies have in common, and how many there are.
    pub copies: Option<(u64, u32)>,
}

#[cfg(not(target_os = "macos"))]
pub fn space(_: &Path) -> Option<Space> {
    None
}

#[cfg(target_os = "macos")]
pub fn space(path: &Path) -> Option<Space> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    const CLONE_REFCNT: libc::attrgroup_t = 0x1000;
    const COPIES: libc::attrgroup_t = libc::ATTR_CMNEXT_CLONEID | CLONE_REFCNT;
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let read = |wanted| {
        let mut attrs = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: wanted,
        };
        // Darwin packs a length, five returned attribute bitmaps, the off_t,
        // the u64 copy ID and the u32 number of copies.
        let mut buf = [0u32; 11];
        // SAFETY: the path is NUL terminated. Both structures are writable for
        // their entire stated lengths and the call retains no pointers.
        let rc = unsafe {
            libc::getattrlist(
                path.as_ptr(),
                &mut attrs as *mut _ as *mut _,
                buf.as_mut_ptr().cast(),
                std::mem::size_of_val(&buf),
                (libc::FSOPT_NOFOLLOW_ANY | libc::FSOPT_ATTR_CMN_EXTENDED) as _,
            )
        };
        (rc == 0 && buf[5] & libc::ATTR_CMNEXT_PRIVATESIZE != 0).then_some(buf)
    };
    // A system that can't count copies may refuse the whole request.
    let buf = read(libc::ATTR_CMNEXT_PRIVATESIZE | COPIES)
        .or_else(|| read(libc::ATTR_CMNEXT_PRIVATESIZE))?;
    let long = |i: usize| buf[i] as u64 | ((buf[i + 1] as u64) << 32);
    Some(Space {
        private: long(6),
        copies: (buf[0] == 44 && buf[5] & COPIES == COPIES).then(|| (long(8), buf[10])),
    })
}

pub fn available(path: &Path) -> Result<u64> {
    let stat = at::statvfs(path)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}
/// Free space once the disk has counted the latest changes. ext4 and other
/// Linux file systems leave a delete out of the figure until they write it
/// down, so a reading taken right after one would say nothing was freed.
pub fn settled(path: &Path) -> Result<u64> {
    #[cfg(target_os = "linux")]
    if let Ok(dir) = File::open(path) {
        // A failed flush only leaves the reading as early as it was.
        let _ = at::syncfs(&dir);
    }
    available(path)
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub relative: PathBuf,
    pub directory: bool,
    /// Where a symbolic link points, from where it is. The check for each
    /// kind of folder says where its links may go, and only a pnpm install's
    /// leave the folder.
    pub link: Option<PathBuf>,
    /// The same file appears more than once.
    pub shared: bool,
    /// One of its other names is outside this folder. Only a pnpm install may
    /// hold such a file, and its check says where that name is.
    pub outside: bool,
    /// How much a file holds.
    pub size: u64,
    pub mtime: Time,
    pub identity: Identity,
    pub digest: String,
}
impl Entry {
    /// What a look at a file or a folder says, without reading it or finding out
    /// where a link points or where its other names are.
    pub(crate) fn of(rel: &Path, m: &Metadata) -> Self {
        Self {
            relative: rel.into(),
            directory: m.is_dir(),
            link: None,
            shared: false,
            outside: false,
            size: m.len(),
            mtime: written(m),
            identity: m.into(),
            digest: String::new(),
        }
    }
    /// The same, with where the link at `path` points if it is one.
    pub(crate) fn at(path: &Path, rel: &Path, m: &Metadata) -> Result<Self> {
        let link = m.is_symlink().then(|| read_link(path)).transpose()?;
        Ok(Self {
            link,
            ..Self::of(rel, m)
        })
    }
}
#[derive(Debug, Default)]
pub struct Manifest {
    pub entries: Vec<Entry>,
    /// Every name, identity, size and time. Nothing has to be read for it, so
    /// a scan can record it for every folder.
    pub outline: String,
    /// The same record with the contents of every file. Empty until they are
    /// read, which happens before anything is deleted.
    pub digest: String,
    /// What its files hold.
    pub length: u64,
    /// What the check of a folder that passed couldn't tell, in plain words.
    pub note: Option<&'static str>,
}
impl Manifest {
    /// Whether this is the folder that a scan recorded. Versions up to 0.2.0
    /// recorded the contents instead.
    pub fn matches(&self, recorded: &str) -> bool {
        !recorded.is_empty() && (recorded == self.outline || recorded == self.digest)
    }
    /// Whether every name of every file in the folder is in it too.
    pub fn whole(&self) -> bool {
        !self.entries.iter().any(|e| e.outside)
    }
}
/// Starts every outline, so it can't be mistaken for a record of contents.
const OUTLINE: &str = "outline-";

fn file_digest(file: File, expected: &Metadata) -> Result<String> {
    let mut hash = blake3::Hasher::new();
    read_through(file, expected, &mut |part| {
        hash.update(part);
    })?;
    Ok(hash.finalize().to_hex().to_string())
}
/// Give `each` the contents of a file that has to stay as `expected` says.
pub(crate) fn read_through(
    mut file: File,
    expected: &Metadata,
    each: &mut dyn FnMut(&[u8]),
) -> Result<()> {
    let same = |m: &Metadata| {
        m.ino() == expected.ino()
            && m.dev() == expected.dev()
            && m.len() == expected.len()
            && written(m) == written(expected)
            // Another checkout can link to the same file of a store meanwhile.
            && (m.nlink() == expected.nlink() || m.nlink().min(expected.nlink()) > 1)
            && m.uid() == uid()
    };
    ensure!(same(&file.metadata()?), "file replaced before hashing");
    let size = (expected.len() as usize + 1).min(256 * 1024);
    let mut part = vec![0; size];
    loop {
        progress::go_on()?;
        match file.read(&mut part) {
            Ok(0) => break,
            Ok(n) => {
                each(&part[..n]);
                progress::read(n as u64);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    ensure!(same(&file.metadata()?), "file changed while hashing");
    Ok(())
}

/// What the files of a worktree look like, to detect edits across review and
/// staging without opening ignored files.
#[derive(Default)]
pub(crate) struct CheckoutStamp {
    hash: blake3::Hasher,
    /// Each file that pnpm's store may have too, by its volume and number.
    linked: BTreeMap<(u64, u64), Linked>,
}
struct Linked {
    /// How many of its names the worktree has, and how many there are.
    here: u64,
    names: u64,
    changed: (i64, i64),
}
impl CheckoutStamp {
    /// Git rewrites the worktree's .git pointer and touches its root on move.
    pub(crate) fn add(&mut self, rel: &Path, m: &Metadata) {
        if rel.as_os_str().is_empty() || rel == Path::new(".git") {
            return;
        }
        let name = rel.as_os_str().as_encoded_bytes();
        self.hash.update(name).update(&[0]);
        let mut changed = (m.ctime(), m.ctime_nsec());
        if stored(rel, m) {
            let new = Linked {
                here: 0,
                names: m.nlink(),
                changed,
            };
            self.linked.entry((m.dev(), m.ino())).or_insert(new).here += 1;
            changed = (0, 0);
        }
        self.numbers(&[
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime() as u64,
            m.mtime_nsec() as u64,
            changed.0 as u64,
            changed.1 as u64,
        ]);
    }
    fn numbers(&mut self, all: &[u64]) {
        for n in all {
            self.hash.update(&n.to_le_bytes());
        }
    }
    /// The stamp of all of them. Nothing outside the worktree moves the change
    /// time of a file that has all of its names here, so that counts as for any
    /// other file. This also returns the last one of those.
    pub(crate) fn end(mut self) -> (String, u64) {
        let mut latest = 0;
        for ((dev, ino), file) in std::mem::take(&mut self.linked) {
            if file.here == file.names {
                let (secs, nanos) = file.changed;
                self.numbers(&[dev, ino, secs as u64, nanos as u64]);
                latest = latest.max(secs.max(0) as u64);
            }
        }
        (self.hash.finalize().to_hex().to_string(), latest)
    }
}

/// The stamp of a worktree that was moved aside, to compare with the reviewed
/// one. A repository inside counts like any other folder. The review gives no
/// stamp to a worktree with one that didn't pass, and one that someone added
/// since, or changed in any way, gives another stamp.
pub(crate) fn checkout_stamp(root: &Path) -> Result<String> {
    let mut stamp = CheckoutStamp::default();
    let volume = identity(root)?.dev;
    for item in walkdir::WalkDir::new(root)
        .min_depth(1)
        .follow_root_links(false)
        .sort_by_file_name()
    {
        let item = item?;
        let rel = item.path().strip_prefix(root)?;
        if rel == Path::new(".git") {
            continue;
        }
        let meta = item.metadata()?;
        ensure!(
            valid_path(rel) && meta.dev() == volume && meta.uid() == uid(),
            "Cannot verify {}",
            rel.display()
        );
        stamp.add(rel, &meta);
    }
    Ok(stamp.end().0)
}

/// Record a folder without reading its files.
pub fn outline(root: &Path) -> Result<Manifest> {
    let walked = walk(root, &|_| false, None)?;
    // Cleanup reads every file once the folder has moved, so refuse one it
    // couldn't read while everything is still in place.
    let open = |m: &Metadata| !m.is_file() || m.mode() & 0o400 != 0;
    ensure!(walked.found.iter().all(open), "a file cannot be read");
    Ok(walked.manifest(String::new()))
}
/// Record a folder and the contents of every file in it.
pub fn manifest(root: &Path) -> Result<Manifest> {
    walk(root, &|_| false, None)?.read(&|_, file, m| file_digest(file, m))
}
/// How far a check of a worktree's files goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// What Git tracks, and only names, sizes and dates of installs, builds
    /// and ignored files. One that goes only because Finder left it is read
    /// too. That's enough to choose a worktree. None can move after it alone.
    Quick,
    /// What every file holds, as before a worktree moves or goes.
    Full,
}
/// Walk through a worktree without its `.git` file and the folders to skip. It
/// may hold only the links that the caller knows. They can point anywhere,
/// because Botmop never follows them and Git removes the worktree.
pub(crate) fn checkout(
    root: &Path,
    skip: &dyn Fn(&Path) -> bool,
    known: &dyn Fn(&Path) -> bool,
) -> Result<Walked> {
    walk(root, skip, Some(known))
}
/// The contents of one recorded file, read now.
pub fn contents(root: &Path, e: &Entry) -> Result<String> {
    if !e.digest.is_empty() {
        return Ok(e.digest.clone());
    }
    let path = root.join(&e.relative);
    let (dir, name) = parent(&path)?;
    let file = regular(&dir, name)?;
    let m = file.metadata()?;
    ensure!(
        Identity::from(&m) == e.identity && written(&m) == e.mtime,
        "file replaced before hashing"
    );
    file_digest(file, &m)
}
/// A folder that was walked through. Its files haven't been read yet.
pub(crate) struct Walked {
    root: PathBuf,
    checkout: bool,
    pub(crate) entries: Vec<Entry>,
    found: Vec<Metadata>,
    outline: String,
}
/// Reads one file and gives the digest of its contents.
pub(crate) type Reader<'a> = &'a (dyn Fn(&Path, File, &Metadata) -> Result<String> + Sync);
impl Walked {
    fn manifest(self, digest: String) -> Manifest {
        let files = self.found.iter().filter(|m| m.is_file());
        Manifest {
            length: files.map(Metadata::len).sum(),
            entries: self.entries,
            outline: self.outline,
            digest,
            note: None,
        }
    }
    /// Read every file.
    pub(crate) fn read(mut self, reader: Reader) -> Result<Manifest> {
        read_all(&self.root, &mut self.entries, &self.found, reader)?;
        let mut hash = blake3::Hasher::new();
        for (e, m) in self.entries.iter().zip(&self.found) {
            let (rel, time) = (&e.relative, listed(self.checkout, &e.relative, m));
            let entry = (rel, m.ino(), m.dev(), m.mode(), time, &e.digest);
            hash.update(&serde_json::to_vec(&entry)?);
        }
        let digest = hash.finalize().to_hex().to_string();
        Ok(self.manifest(digest))
    }
}
/// When a file or folder last changed. A Git worktree move may rewrite .git and
/// touch the checkout root.
fn listed(checkout: bool, rel: &Path, m: &Metadata) -> (i64, i64) {
    if checkout && rel.as_os_str().is_empty() {
        (0, 0)
    } else {
        (m.mtime(), m.mtime_nsec())
    }
}
/// Everything about an entry that can be told without reading it.
///
/// Writing to a file moves its change time, and no program can set that time
/// back. A folder's own change time moves when it is renamed, which staging
/// does, so only its listing time counts. A file with a name `outside` the
/// folder gets a new change time with each link that anyone makes to it or
/// deletes, so its write time has to do. Nothing in it is lost when it goes
/// from here.
pub(crate) fn trace(
    hash: &mut blake3::Hasher,
    checkout: bool,
    rel: &Path,
    m: &Metadata,
    target: Option<&PathBuf>,
    outside: bool,
) -> Result<()> {
    let size = if m.is_dir() { 0 } else { m.len() };
    let changed = if m.is_dir() || outside {
        (0, 0)
    } else {
        (m.ctime(), m.ctime_nsec())
    };
    let time = listed(checkout, rel, m);
    hash.update(&serde_json::to_vec(&(
        rel,
        m.ino(),
        m.dev(),
        m.mode(),
        time,
        size,
        changed,
        target,
    ))?);
    Ok(())
}
/// The outline of everything that `trace` saw.
pub(crate) fn traced(hash: &blake3::Hasher) -> String {
    format!("{OUTLINE}{}", hash.finalize().to_hex())
}
fn walk(
    root: &Path,
    skip: &dyn Fn(&Path) -> bool,
    known: Option<&dyn Fn(&Path) -> bool>,
) -> Result<Walked> {
    let checkout = known.is_some();
    let volume = identity(root)?.dev;
    let mut walk = Walk::new(root)?;
    let mut outline = blake3::Hasher::new();
    let (mut entries, mut found) = (Vec::new(), Vec::new());
    let mut shared: BTreeMap<u64, u64> = BTreeMap::new();
    for e in walkdir::WalkDir::new(root)
        .follow_root_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let rel = e.path().strip_prefix(root).unwrap_or(e.path());
            !skip(rel)
        })
    {
        progress::go_on()?;
        let e = e?;
        let rel = e.path().strip_prefix(root)?;
        if checkout && rel == Path::new(".git") {
            continue;
        }
        let m = e.metadata()?;
        ensure!(
            valid_path(rel)
                && m.dev() == volume
                && m.uid() == uid()
                && (m.is_dir()
                    || (m.is_file() && (m.nlink() == 1 || !checkout))
                    || (m.is_symlink() && m.nlink() == 1 && known.is_none_or(|known| known(rel)))),
            "unsafe entry in manifest"
        );
        let mut target = None;
        let mut digest = String::new();
        if m.is_symlink() {
            let (dir, name) = walk.parent(rel)?;
            let to = link(dir, name)?;
            ensure!(
                checkout || relative(&to) || shortcut(rel),
                "unsafe entry in manifest"
            );
            digest = format!("link to {}", to.display());
            target = Some(to);
        } else if m.is_file() && m.nlink() > 1 {
            *shared.entry(m.ino()).or_insert(m.nlink()) -= 1;
        }
        // Opening each file costs more than the rest, so it comes last.
        entries.push(Entry {
            relative: rel.into(),
            directory: m.is_dir(),
            link: target,
            shared: m.is_file() && m.nlink() > 1,
            outside: false,
            size: m.len(),
            mtime: written(&m),
            identity: (&m).into(),
            digest,
        });
        found.push(m);
    }
    for (e, m) in entries.iter_mut().zip(&found) {
        e.outside = e.shared && shared.get(&m.ino()).is_none_or(|missing| *missing != 0);
        trace(
            &mut outline,
            checkout,
            &e.relative,
            m,
            e.link.as_ref(),
            e.outside,
        )?;
    }
    Ok(Walked {
        root: root.into(),
        checkout,
        entries,
        found,
        outline: traced(&outline),
    })
}
/// Read the files that a walk found, several at a time. One after another
/// takes several times as long in a large install. A file that changed since
/// the walk is an error.
fn read_all(root: &Path, entries: &mut [Entry], found: &[Metadata], reader: Reader) -> Result<()> {
    const PART: usize = 64;
    let files = found.iter().filter(|m| m.is_file());
    progress::expect(files.map(Metadata::len).sum());
    let readers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let readers = readers.min(8).min(entries.len().div_ceil(PART));
    let parts = Mutex::new(entries.chunks_mut(PART).zip(found.chunks(PART)));
    let failed = AtomicBool::new(false);
    let shown = progress::share();
    let read = || -> Result<()> {
        let mut walk = Walk::new(root)?;
        while !failed.load(Relaxed) {
            let part = parts.lock().expect("a reader panicked").next();
            let Some((entries, found)) = part else {
                break;
            };
            for (e, m) in entries.iter_mut().zip(found) {
                if m.is_file() {
                    let (dir, name) = walk.parent(&e.relative)?;
                    e.digest = reader(&e.relative, regular(dir, name)?, m)?;
                }
            }
        }
        Ok(())
    };
    let read = || read().inspect_err(|_| failed.store(true, Relaxed));
    if readers < 2 {
        return read();
    }
    std::thread::scope(|scope| {
        let start = |_| {
            scope.spawn(|| {
                let _shown = shown.show();
                read()
            })
        };
        let all: Vec<_> = (0..readers).map(start).collect();
        let done = all
            .into_iter()
            .map(|t| t.join().expect("a reader panicked"));
        done.collect::<Vec<_>>().into_iter().collect()
    })
}
/// Read files that a caller found by itself, each as it was then.
pub(crate) fn read_found(root: &Path, entries: &mut [Entry], found: &[Metadata]) -> Result<()> {
    read_all(root, entries, found, &|_, file, m| file_digest(file, m))
}

/// Make a folder that only this user can open, with the ones above it.
pub(crate) fn private_folder(path: &Path) -> Result<()> {
    let mut make = fs::DirBuilder::new();
    Ok(make.recursive(true).mode(0o700).create(path)?)
}
/// Opens a folder to get to what is in it. This user may not be allowed to
/// read it.
#[cfg(target_os = "macos")]
const REACH: OFlags = OFlags::from_bits_retain(libc::O_SEARCH as _);
#[cfg(not(target_os = "macos"))]
const REACH: OFlags = OFlags::PATH;
/// Open a folder in `dir`, but never through a link.
fn reach(dir: &File, name: &OsStr) -> Result<File> {
    match open_at(dir, name) {
        Err(e) if denied(&e) => {
            let flags = REACH | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::DIRECTORY;
            Ok(File::from(at::openat(dir, name, flags, Mode::empty())?))
        }
        opened => opened,
    }
}
fn open_at(dir: &File, name: &OsStr) -> Result<File> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::DIRECTORY;
    Ok(File::from(at::openat(dir, name, flags, Mode::empty())?))
}

/// The one folder that a restore may write to, held open. Every look at what
/// is in it and every change goes through this handle, one step at a time and
/// never through a link. Another folder put at the same path gets nothing.
pub(crate) struct Held(File);
impl Held {
    /// Open the folder at this path, which has to be the one `expected` names.
    pub(crate) fn open(path: &Path, expected: &Identity) -> Result<Self> {
        ensure!(path.is_absolute() && valid_path(path), "unsafe path");
        let mut dir = File::open("/")?;
        for part in path.components() {
            if let Component::Normal(name) = part {
                dir = reach(&dir, name)?;
            }
        }
        let m = dir.metadata()?;
        ensure!(
            Identity::from(&m) == *expected && m.uid() == uid(),
            "another folder took the place of {}",
            path.display()
        );
        Ok(Self(dir))
    }
    /// One place in it, by its path from there. An empty one is the folder
    /// itself. The folder that holds the place has to belong to this user.
    pub(crate) fn at<'a>(&self, rel: &'a Path) -> Result<Spot<'a>> {
        ensure!(!rel.is_absolute() && valid_path(rel), "unsafe path");
        let mut dir = self.0.try_clone()?;
        let Some(name) = rel.file_name() else {
            let name = OsStr::new(".");
            return Ok(Spot { dir, name });
        };
        for part in rel.parent().context("missing parent")? {
            dir = reach(&dir, part)?;
        }
        ensure!(dir.metadata()?.uid() == uid(), "a folder has another owner");
        Ok(Spot { dir, name })
    }
    /// Whether nothing is there, and nothing could be there without the
    /// folders above it.
    pub(crate) fn vacant(&self, rel: &Path) -> bool {
        match self.at(rel) {
            Ok(spot) => spot.vacant(),
            Err(e) => e.downcast_ref() == Some(&rustix::io::Errno::NOENT),
        }
    }
    /// Make sure the disk keeps everything that the calls for one place handed
    /// to it. False when this user may not read the folder.
    pub(crate) fn flush(&self) -> Result<bool> {
        match open_at(&self.0, OsStr::new(".")) {
            Ok(open) => Ok(open.sync_all().map(|()| true)?),
            Err(e) if denied(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }
}
/// One place in a folder that is held open.
pub(crate) struct Spot<'a> {
    dir: File,
    name: &'a OsStr,
}
impl Spot<'_> {
    fn stat(&self) -> rustix::io::Result<at::Stat> {
        at::statat(&self.dir, self.name, AtFlags::SYMLINK_NOFOLLOW)
    }
    pub(crate) fn vacant(&self) -> bool {
        self.stat().err() == Some(rustix::io::Errno::NOENT)
    }
    /// Which folder is there. Not a link to one, and not one of another user.
    pub(crate) fn identity(&self) -> Result<Identity> {
        let m = self.stat()?;
        ensure!(
            at::FileType::from_raw_mode(m.st_mode).is_dir() && m.st_uid == uid(),
            "directory changed or has a different owner"
        );
        // The types differ between systems.
        #[allow(clippy::unnecessary_cast)]
        let (dev, ino) = (m.st_dev as u64, m.st_ino as u64);
        let born = None;
        Ok(Identity { dev, ino, born })
    }
    pub(crate) fn digest(&self) -> Result<String> {
        let file = regular(&self.dir, self.name)?;
        let m = file.metadata()?;
        file_digest(file, &m)
    }
    pub(crate) fn read_link(&self) -> Result<PathBuf> {
        link(&self.dir, self.name)
    }
    /// Make a folder that only this user can open. None when something else
    /// made one here first. It's made in `scratch`, a private folder on the
    /// same volume, and `note` hears which one it is before it's here.
    pub(crate) fn new_folder(
        &self,
        scratch: &Path,
        note: &mut dyn FnMut(&Identity) -> Result<()>,
    ) -> Result<Option<Identity>> {
        let private = Permissions::from_mode(0o700);
        let mut made = tempfile::Builder::new();
        let made = made.permissions(private).tempdir_in(scratch)?;
        let which = identity(made.path())?.numbers();
        note(&which)?;
        let (own, name) = parent(made.path())?;
        match at::renameat_with(&own, name, &self.dir, self.name, RenameFlags::NOREPLACE) {
            Err(rustix::io::Errno::EXIST) => return Ok(None),
            moved => moved?,
        }
        let _ = made.keep();
        Ok(Some(which))
    }
    pub(crate) fn new_link(&self, to: &Path) -> Result<()> {
        Ok(at::symlinkat(to, &self.dir, self.name)?)
    }
    /// Copy a file here, where other programs may write meanwhile. It never
    /// replaces a file or a link that one of them puts there first. `scratch`
    /// is a private folder on the same volume.
    pub(crate) fn restore_file(
        &self,
        from: &Path,
        scratch: &Path,
        group: Option<u32>,
    ) -> Result<String> {
        let expected = digest(from)?;
        let (dir, name) = parent(from)?;
        let source = regular(&dir, name)?;
        let access = (source.metadata()?.permissions(), group);
        write_new(source, (&self.dir, self.name), access, &expected, scratch)?;
        Ok(expected)
    }
    /// Give a folder that Botmop made its saved settings. One that took its
    /// place keeps its own. True once the disk has them, which `flush` then
    /// makes sure of.
    pub(crate) fn set_mode(&self, made: &Identity, mode: u32, group: Option<u32>) -> Result<bool> {
        let open = reach(&self.dir, self.name)?;
        let m = open.metadata()?;
        ensure!(
            m.uid() == uid() && Identity::from(&m) == *made,
            "another folder took its place"
        );
        allow(&open, shared(regroup(&open, group), mode))?;
        // It's still open, so this works also when the settings keep this user
        // from reading it.
        match at::fsync(&open) {
            // Linux can't do that for a folder this user could never read.
            Err(rustix::io::Errno::BADF) => Ok(false),
            done => Ok(done.map(|()| true)?),
        }
    }
    /// Take away any access to a folder that it didn't give before, and nothing
    /// else. This user keeps all of theirs, and another group gets none.
    pub(crate) fn narrow(&self, mode: u32, group: u32) -> Result<()> {
        let open = reach(&self.dir, self.name)?;
        let m = open.metadata()?;
        ensure!(m.uid() == uid(), "the folder has another owner");
        let (now, gave) = (m.mode() & 0o7777, mode | 0o700);
        let gave = if m.gid() == group {
            gave
        } else {
            shared(false, gave)
        };
        let to = now & !(0o777 & !gave);
        if to != now {
            allow(&open, to)?;
        }
        Ok(())
    }
    /// Hand the names in a folder to the disk, such as a file just put in it.
    /// False for a folder that this user may write to but not read.
    pub(crate) fn sync_folder(&self) -> Result<bool> {
        match open_at(&self.dir, self.name) {
            Ok(open) => Ok(at::fsync(&open).map(|()| true)?),
            Err(e) if denied(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }
    /// Hand a file's contents to the disk. False for a file that this user may
    /// not read.
    pub(crate) fn sync_file(&self) -> Result<bool> {
        match regular(&self.dir, self.name) {
            Ok(file) => Ok(at::fsync(&file).map(|()| true)?),
            Err(e) if denied(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }
}
/// Open one of Botmop's own files to add to its end. Only this user can read
/// a new one.
pub(crate) fn add_to(path: &Path) -> Result<File> {
    let (dir, name) = parent(path)?;
    let flags = OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE;
    let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mode = Mode::RUSR | Mode::WUSR;
    Ok(File::from(at::openat(&dir, name, flags, mode)?))
}
/// Hand what was written to the disk, without waiting until it's sure to keep
/// it. macOS does that much faster.
pub(crate) fn sync_soon(file: &File) -> Result<()> {
    Ok(at::fsync(file)?)
}
/// Give something restored the group it had. False when this user can't.
fn regroup(open: &File, group: Option<u32>) -> bool {
    let to = |g| Some(at::Gid::from_raw(g));
    group.is_some_and(|g| match at::fchown(open, None, to(g)) {
        Err(rustix::io::Errno::BADF) => at::chown(by_handle(open), None, to(g)).is_ok(),
        done => done.is_ok(),
    })
}
/// Change the settings of a folder that is held open, whatever is in its place
/// by now.
fn allow(open: &File, mode: u32) -> Result<()> {
    let mode = Mode::from_raw_mode(mode as _);
    match at::fchmod(open, mode) {
        Err(rustix::io::Errno::BADF) => Ok(at::chmod(by_handle(open), mode)?),
        done => Ok(done?),
    }
}
/// Linux changes no settings through a handle that `reach` got for a folder
/// this user may not read. It does through this name, which leads to what the
/// handle holds and nowhere else. A newer call can do without it, but not on
/// every Linux that Botmop runs on.
fn by_handle(open: &File) -> PathBuf {
    let fd = std::os::fd::AsRawFd::as_raw_fd(open);
    format!("/proc/self/fd/{fd}").into()
}
/// Without its own group, no group may get what that one had. Its members
/// then count as others, so others get only what both had.
fn shared(kept: bool, mode: u32) -> u32 {
    if kept {
        mode
    } else {
        (mode & !0o2077) | (mode & (mode >> 3) & 0o007)
    }
}
fn open_folder(path: &Path) -> Result<File> {
    let (dir, name) = parent(path)?;
    open_at(&dir, name)
}
fn denied(e: &anyhow::Error) -> bool {
    e.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::ACCESS)
}
/// Make sure the disk keeps a folder's names, such as a file just put in it.
/// Nothing on the way is followed. False for a folder that this user may write
/// to but not read, here or above, which can't be opened for this.
pub(crate) fn sync_folder(path: &Path) -> Result<bool> {
    match open_folder(path) {
        Ok(open) => Ok(open.sync_all().map(|()| true)?),
        Err(e) if denied(&e) => Ok(false),
        Err(e) => Err(e),
    }
}
/// Hold the lock that reading an SQLite database takes. The last program that
/// closes a database deletes the log beside it, unless another one has this.
/// Closing any handle to the file in this process drops it.
pub(crate) fn reading_database(file: &File) -> Result<()> {
    // SAFETY: zeros are a valid value for this plain struct.
    let mut range: libc::flock = unsafe { std::mem::zeroed() };
    range.l_type = libc::F_RDLCK as _;
    range.l_whence = libc::SEEK_SET as _;
    // See https://sqlite.org/src/file/src/os.h
    range.l_start = 0x4000_0002;
    range.l_len = 510;
    let fd = std::os::fd::AsRawFd::as_raw_fd(file);
    // SAFETY: the descriptor stays open and the pointer valid for the call.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETLK, &range) };
    ensure!(rc != -1, "a program is closing the database");
    Ok(())
}
/// Write a new file in private storage, then put it in its place in one step
/// that never replaces anything. If writing stops partway, such as on a full
/// disk, nothing appears there, so a later restore can try again.
fn write_new(
    mut source: impl Read,
    (dir, name): (&File, &OsStr),
    (permissions, group): (Permissions, Option<u32>),
    digest_of: &str,
    scratch: &Path,
) -> Result<()> {
    // Only this user can open it until it's in its place.
    let mut file = tempfile::NamedTempFile::new_in(scratch)?;
    std::io::copy(&mut source, file.as_file_mut())?;
    let mode = shared(regroup(file.as_file(), group), permissions.mode());
    file.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    file.as_file().sync_all()?;
    ensure!(digest(file.path())? == digest_of, "the copy differs");
    // A move leaves no second name in the copy. One left there by a restore
    // that stopped would keep the copy from being deleted.
    let temporary = file.into_temp_path();
    let (own, written) = parent(&temporary)?;
    match at::renameat_with(&own, written, dir, name, RenameFlags::NOREPLACE) {
        Err(rustix::io::Errno::EXIST) => anyhow::bail!("another file is in the way"),
        moved => {
            moved?;
            temporary.keep()?;
            Ok(())
        }
    }
}
/// Copy a file to a new place and read both to be sure that they match.
pub(crate) fn duplicate(from: &Path, to: &Path) -> Result<String> {
    let expected = digest(from)?;
    ensure!(vacant(to), "another file is in the way");
    fs::copy(from, to)?;
    File::open(to)?.sync_all()?;
    ensure!(digest(to)? == expected, "the copy differs");
    Ok(expected)
}

/// Returns the folder it moved from, just before and just after the move.
pub fn move_unique(
    from: &Path,
    to: &Path,
    expected: &Identity,
    from_parent: &Identity,
    to_parent: &Identity,
) -> Result<[Metadata; 2]> {
    let (a, x) = parent(from)?;
    let (b, y) = parent(to)?;
    ensure!(identity(from)? == *expected, "source changed");
    let before = a.metadata()?;
    ensure!(
        Identity::from(&before) == *from_parent && Identity::from(&b.metadata()?) == *to_parent,
        "parent replaced"
    );
    at::renameat_with(&a, x, &b, y, RenameFlags::NOREPLACE)?;
    let after = a.metadata()?;
    a.sync_all()?;
    b.sync_all()?;
    ensure!(identity(to)? == *expected, "moved item changed");
    Ok([before, after])
}

/// Let two files in one folder trade places in one step.
pub(crate) fn swap(a: &Path, b: &Path) -> Result<()> {
    let (from, x) = parent(a)?;
    let (to, y) = parent(b)?;
    at::renameat_with(&from, x, &to, y, RenameFlags::EXCHANGE)?;
    Ok(())
}

/// Remove one file or link that Botmop itself wrote.
pub(crate) fn unlink(path: &Path) -> Result<()> {
    let (dir, name) = parent(path)?;
    at::unlinkat(dir, name, AtFlags::empty())?;
    Ok(())
}

/// Remove one of Botmop's own folders. Fails unless it's empty.
pub(crate) fn unlink_folder(path: &Path) -> Result<()> {
    let (dir, name) = parent(path)?;
    at::unlinkat(dir, name, AtFlags::REMOVEDIR)?;
    Ok(())
}

/// Only the entries in the verified manifest can be unlinked. A newly added
/// child causes rmdir to fail instead of being swept up by a recursive delete.
/// `way` comes before each of them and can end this.
pub(crate) fn discard(
    root: &Path,
    manifest: &Manifest,
    way: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    ensure!(!manifest.digest.is_empty(), "contents were not recorded");
    let mut walk = Walk::new(root)?;
    let (above, itself) = parent(root)?;
    for e in manifest.entries.iter().rev() {
        way()?;
        let (path, (dir, name)) = if e.relative.as_os_str().is_empty() {
            (root.into(), (&above, itself))
        } else {
            (root.join(&e.relative), walk.parent(&e.relative)?)
        };
        // By its whole path, which also shows when a folder above it moved.
        let m = path.symlink_metadata()?;
        ensure!(
            Identity::from(&m) == e.identity
                && m.is_dir() == e.directory
                && m.is_symlink() == e.link.is_some(),
            "staged entry replaced"
        );
        if let Some(target) = &e.link {
            ensure!(link(dir, name)? == *target, "staged link changed");
        } else if !e.directory {
            ensure!(
                file_digest(regular(dir, name)?, &m)? == e.digest,
                "staged file edited"
            );
        }
        at::unlinkat(
            dir,
            name,
            if e.directory {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives some bytes, then fails as a full disk would.
    struct Stops(usize);
    impl Read for Stops {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                return Err(std::io::Error::other("no space left"));
            }
            let n = self.0.min(buf.len());
            buf[..n].fill(b'x');
            self.0 -= n;
            Ok(n)
        }
    }
    /// Another program writes the file while Botmop does.
    struct Races<'a>(&'a Path, &'a [u8]);
    impl Read for Races<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.0.exists() {
                let mut other = File::options().write(true).create_new(true).open(self.0)?;
                std::io::Write::write_all(&mut other, b"theirs")?;
            }
            self.1.read(buf)
        }
    }
    #[test]
    fn a_lost_group_gets_nothing_and_others_no_more_than_it_had() {
        // Its members count as others then.
        assert_eq!(shared(false, 0o604), 0o600);
        assert_eq!(shared(false, 0o644), 0o604);
        assert_eq!(shared(false, 0o2750), 0o700);
        assert_eq!(shared(true, 0o604), 0o604);

        let dir = crate::disposable::folder().unwrap();
        let folder = dir.path().canonicalize().unwrap().join("config");
        fs::DirBuilder::new().mode(0o755).create(&folder).unwrap();
        fs::set_permissions(&folder, Permissions::from_mode(0o755)).unwrap();
        let access = || fs::metadata(&folder).unwrap().mode() & 0o777;
        let gid = fs::metadata(&folder).unwrap().gid();
        let above = folder.parent().unwrap();
        let above = Held::open(above, &identity(above).unwrap()).unwrap();
        let narrow = |mode, group| {
            let config = above.at(Path::new("config")).unwrap();
            config.narrow(mode, group).unwrap();
        };
        narrow(0o707, gid);
        assert_eq!(access(), 0o705);
        narrow(0o707, u32::MAX - 7);
        assert_eq!(access(), 0o700);
        // It never gives more.
        narrow(0o777, gid);
        assert_eq!(access(), 0o700);

        // The same for one that this user may not read.
        let unread = |mode| fs::set_permissions(&folder, Permissions::from_mode(mode)).unwrap();
        unread(0o311);
        narrow(0o701, gid);
        assert_eq!(access(), 0o301);
        let config = above.at(Path::new("config")).unwrap();
        let own = config.identity().unwrap();
        config.set_mode(&own, 0o750, Some(gid)).unwrap();
        assert_eq!(access(), 0o750);
        unread(0o300);
        config.set_mode(&own, 0o755, Some(u32::MAX - 7)).unwrap();
        assert_eq!(access(), 0o705);
        // Another folder in its place keeps its own.
        let other = Identity {
            ino: own.ino + 1,
            ..own
        };
        assert!(config.set_mode(&other, 0o777, None).is_err());
        assert_eq!(access(), 0o705);
    }
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_walk_reads_each_file_in_its_own_folder_and_follows_no_link() {
        let tmp = crate::disposable::folder().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("root");
        // The walk goes down, comes back up and goes down again.
        let files = ["a/deep/er/x", "a/deep/x", "a/x", "b/deep/x", "x", "z/x"];
        for rel in files {
            fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
            fs::write(root.join(rel), rel).unwrap();
        }
        let found = manifest(&root).unwrap();
        let found = found.entries.iter().filter(|e| !e.directory);
        let found = found.map(|e| (e.relative.to_str().unwrap(), e.digest.clone()));
        let each = files.map(|rel| (rel, digest(&root.join(rel)).unwrap()));
        assert_eq!(found.collect::<Vec<_>>(), each);

        let mut walk = Walk::new(&root).unwrap();
        walk.parent(Path::new("a/x")).unwrap();
        // Someone puts a link in place of a folder.
        fs::rename(root.join("b"), root.join("c")).unwrap();
        std::os::unix::fs::symlink(root.join("c"), root.join("b")).unwrap();
        for rel in ["b/x", "b/deep/x", "a/../x", "/x"] {
            assert!(walk.parent(Path::new(rel)).is_err(), "{rel}");
        }
        assert!(walk.parent(Path::new("c/deep/x")).is_ok());
        let link = root.with_file_name("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(Walk::new(&link).is_err());
    }
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn many_files_are_read_in_order_and_one_that_changed_is_refused() {
        let tmp = crate::disposable::folder().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("root");
        for n in 0..1000 {
            let dir = root.join(format!("{}/{}", n % 7, n % 31));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("{n}.js")), format!("file {n}")).unwrap();
        }
        let mut one = manifest(&root).unwrap();
        for e in one.entries.iter().filter(|e| !e.directory) {
            let name = e.relative.file_stem().unwrap().to_str().unwrap();
            let expected = blake3::hash(format!("file {name}").as_bytes());
            assert_eq!(e.digest, expected.to_hex().to_string());
        }
        assert_eq!(one.digest, manifest(&root).unwrap().digest);

        // Someone writes to the last file after the walk found it.
        let found = |e: &Entry| fs::symlink_metadata(root.join(&e.relative)).unwrap();
        let found: Vec<_> = one.entries.iter().map(found).collect();
        read_found(&root, &mut one.entries, &found).unwrap();
        let last = one.entries.iter().rfind(|e| !e.directory).unwrap();
        fs::write(root.join(&last.relative), "something longer").unwrap();
        let e = read_found(&root, &mut one.entries, &found).unwrap_err();
        assert_eq!(e.to_string(), "file replaced before hashing");
    }
    #[test]
    fn a_restore_that_stops_partway_leaves_nothing_half_written() {
        let dir = crate::disposable::folder().unwrap();
        // Botmop follows no link on the way, and macOS keeps /var as one.
        let root = dir.path().canonicalize().unwrap();
        let (to, scratch) = (root.join(".env"), root.join("copy"));
        let write = |source: &mut dyn Read, to: &Path, access, expected: &str| {
            let (dir, name) = parent(to).unwrap();
            write_new(source, (&dir, name), access, expected, &scratch)
        };
        fs::DirBuilder::new().mode(0o700).create(&scratch).unwrap();
        let mode = Permissions::from_mode(0o640);
        let mine = (mode.clone(), Some(fs::metadata(&scratch).unwrap().gid()));
        let left = || fs::read_dir(&scratch).unwrap().count();
        let e = write(&mut Stops(100), &to, mine.clone(), "any").unwrap_err();
        assert!(e.to_string().contains("no space left"), "{e}");
        assert!(vacant(&to) && left() == 0);

        // Once there is space, the same file can be written.
        let data: &[u8] = b"TOKEN=1";
        let expected = blake3::hash(data).to_hex().to_string();
        write(&mut { data }, &to, mine.clone(), &expected).unwrap();
        assert_eq!(read(&to, 64).unwrap(), data);
        assert_eq!(fs::metadata(&to).unwrap().mode() & 0o777, 0o640);

        // With a group this user can't give it, no group shares it.
        let theirs = root.join(".env.other");
        let group = (mode, Some(u32::MAX - 7));
        write(&mut { data }, &theirs, group, &expected).unwrap();
        assert_eq!(fs::metadata(&theirs).unwrap().mode() & 0o777, 0o600);

        // A file that another program writes meanwhile stays as it is.
        let other = root.join("settings");
        let mut racing = Races(&other, data);
        let e = write(&mut racing, &other, mine, &expected).unwrap_err();
        assert!(e.to_string().contains("in the way"), "{e}");
        assert_eq!(read(&other, 64).unwrap(), b"theirs");
        assert_eq!(left(), 0);
    }

    fn copies(list: &[(u64, u64, u64)]) -> Copies {
        let one = |&(id, member, total)| Shared {
            group: (1, id),
            member,
            total,
            bytes: 100 * id,
        };
        Copies(list.iter().map(one).collect())
    }
    fn sum(lists: &[&Copies]) -> u64 {
        together(lists.iter().map(|c| (c.freed(), *c)))
    }

    #[test]
    fn shared_space_is_freed_once_with_the_last_copy() {
        // File 1 has copies in both folders. File 2 has both in the first.
        // File 4 has one more copy somewhere else.
        let mut a = copies(&[(1, 10, 2), (2, 11, 2), (2, 12, 2), (4, 13, 3)]);
        let mut b = copies(&[(1, 20, 2), (4, 21, 3)]);
        let check = |a: &Copies, b: &Copies| {
            assert_eq!((sum(&[a]), sum(&[b]), sum(&[a, b])), (200, 0, 300));
            // The same folder twice isn't another copy.
            assert_eq!(sum(&[b, b]), 0);
        };
        check(&a, &b);
        assert_eq!((a.waiting(), b.waiting()), (500, 500));
        Copies::compact(&mut [&mut a, &mut b]);
        check(&a, &b);
        // Nothing here can free the file with a copy somewhere else.
        assert_eq!((a.waiting(), b.waiting()), (100, 100));
        assert_eq!((a.0.len(), b.0.len()), (2, 1));
    }
}
