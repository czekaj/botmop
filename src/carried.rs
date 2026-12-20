//! What an agent tool puts in a worktree besides the work itself: the main
//! checkout's settings, a link to its packages and an empty folder. Deleting
//! these loses nothing, because the main checkout has the original. Anything
//! that differs from it counts as someone's own file.
use crate::{
    disk::{self, Entry, Manifest},
    git::Tree,
};
use anyhow::Result;
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const FOLDER: &str = ".claude";
const SETTINGS: &str = ".claude/settings.local.json";
const WRITES: &str = ".claude/.cc-writes";
const PACKAGES: &str = "node_modules";

/// Record the ones that are here. A folder comes before what it holds, and
/// having a record doesn't mean that the folder holds nothing else.
pub fn find(t: &Tree) -> Result<Manifest> {
    let mut found = Manifest::default();
    for rel in [FOLDER, WRITES, SETTINGS, PACKAGES] {
        if !t.files(&t.path.join(rel))?.is_empty() {
            continue;
        }
        found.entries.extend(entry(t, Path::new(rel)));
    }
    let seen: Vec<_> = found
        .entries
        .iter()
        .map(|e| (&e.relative, &e.identity, e.mtime, &e.link, &e.digest))
        .collect();
    found.digest = crate::id(&serde_json::to_vec(&seen)?);
    Ok(found)
}

fn entry(t: &Tree, rel: &Path) -> Option<Entry> {
    let (path, original) = (t.path.join(rel), t.repo.join(rel));
    let m = path.symlink_metadata().ok()?;
    if m.uid() != disk::uid() || m.dev() != t.root_id.dev {
        return None;
    }
    let mut link: Option<PathBuf> = None;
    let mut digest = String::new();
    let expected = if rel == Path::new(SETTINGS) {
        digest = disk::digest(&path).ok()?;
        m.nlink() == 1 && disk::digest(&original).ok()? == digest
    } else if rel == Path::new(PACKAGES) {
        link = path.read_link().ok();
        link.as_ref() == Some(&original) && disk::identity(&original).is_ok()
    } else {
        m.is_dir()
    };
    expected.then(|| Entry {
        relative: rel.into(),
        directory: m.is_dir(),
        link,
        shared: false,
        mtime: m.mtime(),
        identity: (&m).into(),
        digest,
    })
}
