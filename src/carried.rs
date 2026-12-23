//! What a finished worktree holds besides the work itself and the folders
//! that Botmop verifies.
//!
//! An agent tool puts the main checkout's settings and a link to its packages
//! there. Deleting these loses nothing, because the main checkout has the
//! original. Anything that differs from it counts as someone's own file.
//!
//! The project's own scripts leave ignored files too, and nothing says which
//! ones they can make again. A rule can take them along once Botmop has a
//! copy of each.
use crate::{
    artifact,
    disk::{self, Entry, Manifest, Reading},
    git::Tree,
};
use anyhow::{Result, ensure};
use std::{
    collections::BTreeMap,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// The folders that hold what an agent tool leaves.
const FOLDERS: [&str; 2] = [".claude", ".claude/.cc-writes"];
const SETTINGS: &str = ".claude/settings.local.json";
const PACKAGES: &str = "node_modules";
const REPOSITORY: [&str; 3] = ["HEAD", "objects", "refs"];

/// Record what matches the main checkout. The digest also covers the folders
/// it is in, as in 0.3.6, so a worktree that 0.3.6 set aside still matches.
pub fn find(t: &Tree) -> Result<Manifest> {
    let mut found = Manifest::default();
    let places = [FOLDERS[0], FOLDERS[1], SETTINGS, PACKAGES];
    let tracked = t.tracked_at(&places)?;
    for rel in places {
        if tracked.iter().any(|file| file.starts_with(rel)) {
            continue;
        }
        found.entries.extend(entry(t, Path::new(rel)));
    }
    let mut found = recorded(found)?;
    found.entries.retain(|e| !e.directory);
    Ok(found)
}
fn recorded(mut found: Manifest) -> Result<Manifest> {
    let seen: Vec<_> = found
        .entries
        .iter()
        .map(|e| (&e.relative, &e.identity, e.mtime, &e.link, &e.digest))
        .collect();
    found.digest = crate::id(&serde_json::to_vec(&seen)?);
    Ok(found)
}
/// Record every file that the project's rules ignore, outside the `generated`
/// folders and what matches the main checkout. A folder comes before what it
/// holds. A name that means local data or credentials stops it, and so does an
/// install that Botmop couldn't verify, because a copy leaves installs out. So
/// does a repository, because the copy of its history wouldn't last. What a
/// test run writes, and scratch files in `.local`, can go when `reports` says
/// so.
pub fn ignored(
    t: &Tree,
    generated: &BTreeMap<PathBuf, String>,
    carried: &Manifest,
    reports: bool,
    reading: Reading,
) -> Result<Manifest> {
    let known = |rel: &Path| {
        generated.contains_key(rel) || carried.entries.iter().any(|e| e.relative == rel)
    };
    let mut found = Manifest::default();
    let (mut outline, mut files) = (blake3::Hasher::new(), vec![]);
    for top in t.ignored_files()? {
        let mut walk = walkdir::WalkDir::new(t.path.join(top))
            .follow_root_links(false)
            .sort_by_file_name()
            .into_iter();
        while let Some(e) = walk.next() {
            let e = e?;
            let (rel, m) = (e.path().strip_prefix(&t.path)?, e.metadata()?);
            if known(rel) {
                if m.is_dir() {
                    walk.skip_current_dir();
                }
                continue;
            }
            let part = REPOSITORY.iter().any(|name| rel.ends_with(name));
            let inside = part && e.path().parent().is_some_and(repository);
            ensure!(!inside, "incomplete");
            // An empty folder holds no data, whatever its name.
            let package = !m.is_dir() && rel.iter().any(|part| part == PACKAGES);
            ensure!(!package, "unverified_packages");
            ensure!(m.is_dir() || !personal(rel, reports), "sensitive_file");
            let single = (m.is_file() || m.is_symlink()) && m.nlink() == 1;
            ensure!(
                disk::valid_path(rel)
                    && m.dev() == t.root_id.dev
                    && m.uid() == disk::uid()
                    && (m.is_dir() || single),
                "unsafe_entry"
            );
            let link = m.is_symlink().then(|| disk::read_link(e.path()));
            let link = link.transpose()?;
            disk::trace(&mut outline, false, rel, &m, link.as_ref())?;
            found.entries.push(Entry {
                relative: rel.into(),
                directory: m.is_dir(),
                link,
                shared: false,
                mtime: m.mtime(),
                digest: String::new(),
                identity: (&m).into(),
            });
            files.push(m);
        }
    }
    if reading == Reading::Full {
        disk::read_found(&t.path, &mut found.entries, &files)?;
    }
    found.outline = disk::traced(&outline);
    recorded(found)
}
/// Whether an ignored file or folder holds local data or credentials, going
/// by names alone. Only a folder whose own name says so is looked through, so
/// this is quick. `ignored` goes through every other one.
pub fn holds(t: &Tree, top: &Path, reports: bool) -> Result<bool> {
    if !personal(top, reports) {
        return Ok(false);
    }
    for e in walkdir::WalkDir::new(t.path.join(top)).follow_root_links(false) {
        let e = e?;
        if !e.file_type().is_dir() && personal(e.path().strip_prefix(&t.path)?, reports) {
            return Ok(true);
        }
    }
    Ok(false)
}
/// Whether a name on the way to this file means local data or credentials.
fn personal(rel: &Path, reports: bool) -> bool {
    rel.ancestors()
        .any(|p| artifact::suspect(p) && !built(p, rel) && !(reports && artifact::report(p)))
}
/// What Git itself looks for in a repository, which needs no `.git` around it.
fn repository(dir: &Path) -> bool {
    let [head, folders @ ..] = REPOSITORY.map(|name| dir.join(name));
    !disk::vacant(&head) && folders.iter().all(|folder| folder.is_dir())
}
/// Wrangler keeps local databases in `.wrangler`, so that name means data.
/// What it bundles in `tmp` isn't data, and neither is the file that tells it
/// where a build is.
fn built(folder: &Path, rel: &Path) -> bool {
    let below = rel.strip_prefix(folder);
    folder.ends_with(".wrangler")
        && below.is_ok_and(|p| p.starts_with("tmp") || p == Path::new("deploy/config.json"))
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
    } else if FOLDERS.iter().any(|folder| rel == Path::new(folder)) {
        m.is_dir()
    } else {
        link = path.read_link().ok();
        link.as_ref() == Some(&original) && disk::identity(&original).is_ok()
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
