//! The program that Electron downloads the first time someone starts it.
//!
//! npm is done by then, so the program is newer than npm's record, and on a Mac
//! it has links in it. Electron unpacks it with a package of its own, which gives
//! every file the date it has in the download. That is one date for all of them,
//! so a file that someone changed or added has another one. Versions before
//! 40.10.3, 41.7.2 and 42.4 don't have that package.
use super::{CHANGED, Entry, Map, Result, Value, disk, npm};
use anyhow::ensure;
use std::path::Path;

pub(super) const PACKAGE: &str = "node_modules/electron";
const UNPACKER: &str = "@electron-internal/extract-zip";
/// Where the program is.
const PROGRAM: &str = "electron/dist";
/// Which file in there to start.
pub(super) const START: &str = "electron/path.txt";

/// Whether this Electron keeps the dates of its download, by npm's record.
pub(super) fn dated(packages: &Map<String, Value>) -> bool {
    let record = packages.get(PACKAGE);
    record.is_some_and(|record| record["dependencies"][UNPACKER].is_string())
}
/// Whether Electron wrote this itself, once it had checked out.
pub(super) fn part(rel: &Path) -> bool {
    rel == Path::new(START) || rel.starts_with(PROGRAM)
}
/// Whether the program is there. It has to be the whole program of this version
/// and nothing else.
pub(super) fn program(root: &Path, packages: &Map<String, Value>, found: &[Entry]) -> Result<bool> {
    let files = found
        .iter()
        .filter(|e| !e.directory && e.link.is_none() && part(&e.relative) && !npm::nobodys(e));
    if !dated(packages) || files.clone().next().is_none() {
        return Ok(false);
    }
    let text = |rel: &str| {
        let text = disk::read(&root.join(rel), 1024).unwrap_or_default();
        String::from_utf8(text).unwrap_or_default()
    };
    let date = |rel: &str| {
        let rel = Path::new(PROGRAM).join(rel);
        files.clone().find(|e| e.relative == rel).map(|e| e.mtime)
    };
    let start = text(START);
    let known = ["Electron.app/Contents/MacOS/Electron", "electron"];
    let version = text("electron/dist/version");
    let made = date("version");
    let same = |e: &Entry| Some(e.mtime) == made || e.relative == Path::new(START);
    ensure!(
        known.contains(&start.as_str())
            && made.is_some()
            && date(&start) == made
            && packages[PACKAGE]["version"] == version.trim_start_matches('v')
            && files.clone().all(same),
        CHANGED
    );
    Ok(true)
}
/// Whether a link is one of those that every framework on a Mac has: to its
/// current version, and to what is in there.
pub(super) fn link(rel: &Path, target: &Path) -> bool {
    let frameworks = Path::new(PROGRAM).join("Electron.app/Contents/Frameworks");
    let parts = rel.strip_prefix(frameworks).ok();
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    let framework =
        |name: &&std::ffi::OsStr| Path::new(name).extension() == Some("framework".as_ref());
    match parts[..] {
        [name, versions, current] if framework(&name) => {
            versions == "Versions" && current == "Current" && target == Path::new("A")
        }
        [name, part] if framework(&name) => target == Path::new("Versions/Current").join(part),
        _ => false,
    }
}
