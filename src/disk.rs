//! Disk accounting and the only primitives that can discard output files.
//! Keep directory descriptors pinned across a rename or unlink.
use anyhow::{Context, Result, ensure};
use rustix::fs::{self as at, AtFlags, Mode, OFlags, RenameFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata},
    io::Read,
    os::unix::{ffi::OsStringExt, fs::MetadataExt},
    path::{Component, Path, PathBuf},
};

pub fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
}
impl From<&Metadata> for Identity {
    fn from(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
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
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
    }
}
pub fn latest(m: &Metadata) -> u64 {
    m.mtime().max(m.ctime()).max(0) as u64
}

pub fn identity(path: &Path) -> Result<Identity> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_dir() && m.uid() == uid() && path.canonicalize()? == path,
        "directory changed or has a different owner"
    );
    Ok((&m).into())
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
    let mut dir = File::open("/")?;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::DIRECTORY;
    for part in path.parent().context("missing parent")?.components() {
        if let Component::Normal(name) = part {
            dir = File::from(at::openat(&dir, name, flags, Mode::empty())?);
        }
    }
    Ok((dir, path.file_name().context("missing file name")?))
}

pub fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let (dir, name) = parent(path)?;
    let file = regular(&dir, name)?;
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

/// Matches the digest a manifest records for the same contents.
pub fn digest(path: &Path) -> Result<String> {
    let (dir, name) = parent(path)?;
    let file = regular(&dir, name)?;
    let m = file.metadata()?;
    file_digest(file, &m)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    pub allocated: u64,
    pub exclusive: u64,
    pub unknown: u64,
    pub files: u64,
    pub shared_links: u64,
    pub latest: u64,
}
impl Usage {
    pub fn add(&mut self, m: &Metadata, private: Option<u64>, changed: u64) {
        self.latest = self.latest.max(changed);
        if !m.is_file() {
            return;
        }
        self.files += 1;
        let blocks = m.blocks() * 512;
        self.allocated += blocks;
        if m.nlink() > 1 {
            self.shared_links += blocks;
        } else if let Some(bytes) = private {
            self.exclusive += bytes;
        } else {
            self.unknown += blocks;
        }
    }
    pub fn merge(&mut self, other: &Self) {
        self.allocated += other.allocated;
        self.exclusive += other.exclusive;
        self.unknown += other.unknown;
        self.files += other.files;
        self.shared_links += other.shared_links;
        self.latest = self.latest.max(other.latest);
    }
    pub fn estimate(&self) -> u64 {
        self.exclusive + self.unknown
    }
}

#[cfg(not(target_os = "macos"))]
pub fn private_bytes(_: &Path) -> Option<u64> {
    None
}

#[cfg(target_os = "macos")]
pub fn private_bytes(path: &Path) -> Option<u64> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE,
    };
    // Darwin packs a length, five returned attribute bitmaps and the off_t.
    let mut buf = [0u32; 8];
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
    if rc != 0 || buf[0] != 32 || buf[5] & libc::ATTR_CMNEXT_PRIVATESIZE == 0 {
        return None;
    }
    Some(buf[6] as u64 | ((buf[7] as u64) << 32))
}

pub fn available(path: &Path) -> Result<u64> {
    let stat = at::statvfs(path)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub relative: PathBuf,
    pub directory: bool,
    /// Where a symbolic link points. It never leaves the manifest's folder.
    pub link: Option<PathBuf>,
    /// The same file appears more than once, always inside this manifest.
    pub shared: bool,
    pub mtime: i64,
    pub identity: Identity,
    pub digest: String,
}
#[derive(Debug)]
pub struct Manifest {
    pub entries: Vec<Entry>,
    pub digest: String,
}

fn file_digest(mut file: File, expected: &Metadata) -> Result<String> {
    let same = |m: &Metadata| {
        m.ino() == expected.ino()
            && m.dev() == expected.dev()
            && m.len() == expected.len()
            && m.mtime() == expected.mtime()
            && m.mtime_nsec() == expected.mtime_nsec()
            && m.nlink() == expected.nlink()
            && m.uid() == uid()
    };
    ensure!(same(&file.metadata()?), "file replaced before hashing");
    let mut hash = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hash)?;
    ensure!(same(&file.metadata()?), "file changed while hashing");
    Ok(hash.finalize().to_hex().to_string())
}

pub fn manifest(root: &Path) -> Result<Manifest> {
    record(root, None)
}
/// Record a worktree without its `.git` file and the folders to skip.
pub fn checkout(root: &Path, skip: &dyn Fn(&Path) -> bool) -> Result<Manifest> {
    record(root, Some(skip))
}
fn record(root: &Path, skip: Option<&dyn Fn(&Path) -> bool>) -> Result<Manifest> {
    let checkout = skip.is_some();
    let volume = identity(root)?.dev;
    let mut hash = blake3::Hasher::new();
    let mut entries = Vec::new();
    let mut shared: BTreeMap<u64, u64> = BTreeMap::new();
    for e in walkdir::WalkDir::new(root)
        .follow_root_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let rel = e.path().strip_prefix(root).unwrap_or(e.path());
            !skip.is_some_and(|skip| skip(rel))
        })
    {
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
                    || (m.is_symlink() && m.nlink() == 1 && !checkout)),
            "unsafe entry in manifest"
        );
        let mut target = None;
        let digest = if m.is_dir() {
            String::new()
        } else {
            let (dir, name) = parent(e.path())?;
            if m.is_file() {
                if m.nlink() > 1 {
                    *shared.entry(m.ino()).or_insert(m.nlink()) -= 1;
                }
                file_digest(regular(&dir, name)?, &m)?
            } else {
                let to = link(&dir, name)?;
                ensure!(resolve(rel, &to).is_some(), "unsafe entry in manifest");
                let digest = format!("link to {}", to.display());
                target = Some(to);
                digest
            }
        };
        // A Git worktree move may rewrite .git and touch the checkout root.
        let timestamp = if checkout && rel.as_os_str().is_empty() {
            (0, 0)
        } else {
            (m.mtime(), m.mtime_nsec())
        };
        hash.update(&serde_json::to_vec(&(
            rel,
            m.ino(),
            m.dev(),
            m.mode(),
            timestamp,
            &digest,
        ))?);
        entries.push(Entry {
            relative: rel.into(),
            directory: m.is_dir(),
            link: target,
            shared: m.is_file() && m.nlink() > 1,
            mtime: m.mtime(),
            identity: (&m).into(),
            digest,
        });
    }
    // Every other name for the same file must be in this folder too.
    ensure!(
        shared.values().all(|missing| *missing == 0),
        "unsafe entry in manifest"
    );
    Ok(Manifest {
        entries,
        digest: hash.finalize().to_hex().to_string(),
    })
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

/// Only the entries in the verified manifest can be unlinked. A newly added
/// child causes rmdir to fail instead of being swept up by a recursive delete.
pub(crate) fn discard(root: &Path, manifest: &Manifest) -> Result<()> {
    for e in manifest.entries.iter().rev() {
        let path = if e.relative.as_os_str().is_empty() {
            root.into()
        } else {
            root.join(&e.relative)
        };
        let (dir, name) = parent(&path)?;
        let m = path.symlink_metadata()?;
        ensure!(
            Identity::from(&m) == e.identity
                && m.is_dir() == e.directory
                && m.is_symlink() == e.link.is_some(),
            "staged entry replaced"
        );
        if let Some(target) = &e.link {
            ensure!(link(&dir, name)? == *target, "staged link changed");
        } else if !e.directory {
            ensure!(
                file_digest(regular(&dir, name)?, &m)? == e.digest,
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
