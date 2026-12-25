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
//!
//! Finder leaves a file in each folder that someone opens. It only stores how
//! the folder looks, so any rule can take it along.
use crate::{
    artifact,
    disk::{self, Entry, Manifest, Reading},
    git::{self, Tree},
    progress,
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
const FINDER: &str = ".DS_Store";
/// How Finder starts that file.
const SIGNATURE: &[u8] = b"\0\0\0\x01Bud1";
/// Far more than Finder needs for the look of one folder.
const FINDER_LIMIT: u64 = 16 * 1024 * 1024;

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
        .map(|e| (&e.relative, &e.identity, e.mtime.0, &e.link, &e.digest))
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
            ensure!(!git::repository(e.path()), git::NESTED);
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
            disk::trace(&mut outline, false, rel, &m, link.as_ref(), false)?;
            found.entries.push(Entry {
                relative: rel.into(),
                directory: m.is_dir(),
                link,
                shared: false,
                outside: false,
                size: m.len(),
                mtime: disk::written(&m),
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
/// Add the files that Finder left to the ones that go along. Git may list one
/// as ignored only because of someone's personal rules, and it goes too. A
/// file with that name that doesn't start as Finder's does isn't added. Each
/// is read whole, so what goes later is what had the signature.
pub fn finder(
    t: &Tree,
    generated: &BTreeMap<PathBuf, String>,
    carried: &Manifest,
    mut found: Manifest,
) -> Result<Manifest> {
    let (mut left, mut outline) = (vec![], blake3::Hasher::new());
    outline.update(found.outline.as_bytes());
    for top in t.untracked()? {
        let mut walk = walkdir::WalkDir::new(t.path.join(top))
            .follow_root_links(false)
            .sort_by_file_name()
            .into_iter();
        while let Some(e) = walk.next() {
            progress::go_on()?;
            let e = e?;
            let rel = e.path().strip_prefix(&t.path)?;
            // A copy leaves every install out, so nothing goes from one that
            // Botmop couldn't verify. Git can also name a file inside one.
            let install = rel.iter().any(|part| part == PACKAGES);
            if e.file_type().is_dir() {
                if install || generated.contains_key(rel) {
                    walk.skip_current_dir();
                }
                continue;
            }
            let listed = || [carried, &found].into_iter().flat_map(|m| &m.entries);
            if install || e.file_name() != FINDER || listed().any(|e| e.relative == rel) {
                continue;
            }
            let m = e.metadata()?;
            let own = m.is_file() && m.nlink() == 1 && m.uid() == disk::uid();
            if !own || m.dev() != t.root_id.dev || !disk::valid_path(rel) {
                continue;
            }
            let Ok(text) = disk::read(e.path(), FINDER_LIMIT) else {
                continue;
            };
            if !text.starts_with(SIGNATURE) {
                continue;
            }
            progress::expect(text.len() as u64);
            progress::read(text.len() as u64);
            disk::trace(&mut outline, false, rel, &m, None, false)?;
            left.push(Entry {
                relative: rel.into(),
                directory: false,
                link: None,
                shared: false,
                outside: false,
                size: m.len(),
                mtime: disk::written(&m),
                digest: blake3::hash(&text).to_hex().to_string(),
                identity: (&m).into(),
            });
        }
    }
    // Without one, a worktree that an earlier version set aside still matches.
    if left.is_empty() {
        return Ok(found);
    }
    found.entries.extend(left);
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
        outside: false,
        size: m.len(),
        mtime: disk::written(&m),
        identity: (&m).into(),
        digest,
    })
}
