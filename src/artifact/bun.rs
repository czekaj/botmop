//! Packages that someone changed in an install that Bun made.
//!
//! `bun patch` puts a fresh copy of a package in its own place for someone to
//! edit, and leaves no mark of that. Until `bun patch --commit`, the edit is
//! nowhere else. Bun writes each package in one go, so an edit shows by its date
//! as it does in an npm install.
use super::{json, npm};
use crate::{disk::Entry, git::Tree};
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

const LOCKFILES: [&str; 2] = ["bun.lock", "bun.lockb"];
/// What other package managers write in a folder that they fill.
const OTHERS: [&str; 4] = [
    ".package-lock.json",
    ".modules.yaml",
    ".yarn-integrity",
    ".yarn-state.yml",
];

/// Whether Bun filled this `node_modules`. It writes nothing there that says so,
/// so this goes by the lockfile of the project or of a workspace around it.
pub(crate) fn fills(t: &Tree, install: &Path) -> bool {
    let has = |dir: &Path, names: &[&str]| {
        let dir = t.path.join(dir);
        names.iter().any(|name| dir.join(name).is_file())
    };
    let mut above = install.ancestors().skip(1);
    !has(install, &OTHERS) && above.any(|dir| has(dir, &LOCKFILES))
}

/// A package with a file that came after the rest of it.
pub(crate) struct Changed {
    /// Its place in the worktree.
    pub folder: PathBuf,
    /// The package can have written that file itself, when Bun installed it.
    pub script: bool,
}
impl Changed {
    /// The package's name, such as `@vue/shared`.
    pub fn name(&self) -> PathBuf {
        let mut parts: Vec<_> = self.folder.iter().collect();
        let after = parts.iter().rposition(|part| *part == "node_modules");
        parts.drain(..after.map_or(0, |at| at + 1)).for_each(drop);
        parts.into_iter().collect()
    }
}
/// The changed packages in an install, from what is in its folder.
pub(crate) fn changed(t: &Tree, install: &Path, found: &[Entry]) -> Vec<Changed> {
    let described = found
        .iter()
        .filter(|e| !e.directory && e.relative.ends_with("package.json"));
    // Every package by its folder, as npm's record has them.
    let packages: Map<_, _> = described
        .filter_map(|e| {
            Path::new("node_modules")
                .join(&e.relative)
                .parent()
                .map(Path::to_owned)
        })
        .filter(|folder| package(folder))
        .filter_map(|folder| Some((folder.to_str()?.to_owned(), Value::Null)))
        .collect();
    let folder = |name: &str| install.with_file_name(name);
    let late = npm::late(&packages, &BTreeSet::new(), found);
    // Reading what every package says about itself would take a while.
    let scripts: BTreeSet<_> = late
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| writes(&t.path.join(folder(name))))
        .collect();
    npm::late(&packages, &scripts, found)
        .into_iter()
        // Electron downloads its whole program the first time it starts.
        .filter(|(name, _)| !name.ends_with("node_modules/electron"))
        .map(|(name, _)| Changed {
            folder: folder(name),
            script: scripts.contains(name),
        })
        .collect()
}
/// Whether this is the folder of a package, such as `node_modules/@vue/shared`.
fn package(folder: &Path) -> bool {
    let Some(mut around) = folder.parent() else {
        return false;
    };
    let scope = around.file_name().and_then(|name| name.to_str());
    if scope.is_some_and(|name| name.starts_with('@')) {
        around = around.parent().unwrap_or(around);
    }
    around.ends_with("node_modules")
}
/// Whether a package can write files of its own when it's installed.
fn writes(folder: &Path) -> bool {
    let says = json(&folder.join("package.json")).unwrap_or_default();
    let script = |name| says["scripts"][name].is_string();
    ["preinstall", "install", "postinstall"]
        .into_iter()
        .any(script)
        || folder.join("binding.gyp").is_file()
}
