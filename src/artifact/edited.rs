//! What may be someone's own in an install.
//!
//! The next install brings the packages back, but not what someone changed in
//! one or put beside them. Only npm and pnpm write down which packages they
//! installed, and only pnpm knows the files of each. For the others this goes by
//! the lockfile and by dates. It looks for whatever a copy should have, so a
//! wrong guess costs some space for a while.
use super::{
    json,
    npm::{self, Later},
};
use crate::{
    disk::{self, Entry},
    git::Tree,
};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env,
    path::{Path, PathBuf},
};

/// A package with a file that may be someone's own, or something that no package
/// manager put there.
pub(crate) struct Own {
    /// Its place in the worktree.
    pub place: PathBuf,
    /// Nothing else would have written it.
    pub sure: bool,
}
impl Own {
    /// The package's name, such as `@vue/shared`.
    pub fn name(&self) -> PathBuf {
        let mut parts: Vec<_> = self.place.iter().collect();
        let after = parts.iter().rposition(|part| *part == "node_modules");
        parts.drain(..after.map_or(0, |at| at + 1)).for_each(drop);
        parts.into_iter().collect()
    }
    /// Electron downloads its whole program the first time it starts. That is a
    /// lot to copy, and hardly ever someone's own.
    pub fn electron(&self) -> bool {
        self.place.ends_with("node_modules/electron")
    }
}

enum Manager {
    Pnpm,
    Npm,
    /// Bun or Yarn, which keep no list of the packages in there.
    Unlisted,
}
/// What filled a `node_modules` folder, with the project that says so. In a
/// workspace, that can be one around the folder's own.
fn filled<'a>(t: &Tree, install: &'a Path) -> Option<(&'a Path, Manager)> {
    install.ancestors().skip(1).find_map(|project| {
        let dir = t.path.join(project);
        let has = |name: &str| dir.join(name).is_file();
        let manager = if has("node_modules/.modules.yaml") {
            Manager::Pnpm
        } else if has("node_modules/.package-lock.json") {
            Manager::Npm
        } else if ["bun.lock", "bun.lockb", "yarn.lock"].into_iter().any(has) {
            Manager::Unlisted
        } else {
            return None;
        };
        Some((project, manager))
    })
}

/// What may be someone's own in this `node_modules`, from what is in it. None
/// when nothing says which packages belong there.
pub(crate) fn own(t: &Tree, install: &Path, found: &[Entry]) -> Option<Vec<Own>> {
    let around = install.parent()?;
    let (project, manager) = filled(t, install)?;
    let mut packages = Map::new();
    let mut own = BTreeMap::new();
    match manager {
        // There are only links to the packages. Their files are for pnpm's store
        // to confirm.
        Manager::Pnpm => (),
        Manager::Npm => {
            let (listed, end) = npm::listed(t, project, around).ok()?;
            packages = listed;
            for (name, sure) in npm::changed(&packages, end, found) {
                own.insert(around.join(name), sure);
            }
        }
        Manager::Unlisted => {
            packages = described(found);
            let dir = t.path.join(project);
            if let Some(listed) = names(&dir) {
                let mut known = packages.clone();
                known.retain(|place, _| listed.has(place));
                // Otherwise the lockfile isn't the one of this install.
                if known.len() * 2 >= packages.len() {
                    packages = known;
                }
            }
            for (name, later) in npm::late(&packages, &BTreeSet::new(), found) {
                let place = around.join(name);
                let sure = later == Later::Yes && !writes(&t.path.join(&place));
                own.insert(place, sure);
            }
            let edits = if bun(&dir) {
                patched(&t.path.join(around), &packages)
            } else {
                vec![]
            };
            for name in edits {
                let place = around.join(name);
                let sure = !writes(&t.path.join(&place));
                own.insert(place, sure);
            }
        }
    }
    let packaged = |rel: &Path| npm::package(&packages, &Path::new("node_modules").join(rel));
    for e in npm::beside(found, |rel| packaged(rel).is_some()) {
        let mut parts = e.relative.iter();
        let mut place = install.join(parts.next()?);
        let scope = e.relative.as_os_str().as_encoded_bytes()[0] == b'@';
        place.extend(parts.next().filter(|_| scope));
        own.insert(place, true);
    }
    // A build can put packages in a folder of its own, as Next.js does to run
    // without the rest. That isn't an install, and the next build makes it again.
    let member = || {
        let about = t.path.join(around).join("package.json");
        project == around || t.tracked(&about).is_ok()
    };
    if !own.is_empty() && !member() {
        own.clear();
    }
    let own = own.into_iter().map(|(place, sure)| Own { place, sure });
    Some(own.collect())
}

/// Every package by its folder, as npm's record has them.
fn described(found: &[Entry]) -> Map<String, Value> {
    let files = found.iter().filter(|e| !e.directory && e.link.is_none());
    files
        .filter(|e| e.relative.ends_with("package.json"))
        .filter_map(|e| {
            let place = Path::new("node_modules").join(&e.relative);
            place.parent().map(Path::to_owned)
        })
        .filter(|folder| package(folder))
        .filter_map(|folder| Some((folder.to_str()?.to_owned(), Value::Null)))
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

/// Whether it was Bun rather than Yarn. Yarn leaves a file in there, and a project
/// can have a lockfile from before it changed from one to the other.
fn bun(project: &Path) -> bool {
    let has = |names: &[&str]| names.iter().any(|name| project.join(name).is_file());
    let yarn = [
        "node_modules/.yarn-integrity",
        "node_modules/.yarn-state.yml",
    ];
    has(&["bun.lock", "bun.lockb"]) && !has(&yarn)
}

/// The names in a lockfile.
struct Names(HashSet<String>);
impl Names {
    /// Whether it has the package in this place. Only one at the top of an
    /// install counts. One that is deeper belongs to the package around it.
    fn has(&self, place: &str) -> bool {
        let name = place.trim_start_matches("node_modules/");
        name.starts_with('.') || name.contains("node_modules/") || self.0.contains(name)
    }
}
/// The names of the packages that the project's lockfile asks for. None when it
/// can't be read, as with the one that Bun wrote before 1.2.
fn names(project: &Path) -> Option<Names> {
    let lock = if bun(project) {
        "bun.lock"
    } else {
        "yarn.lock"
    };
    let text = disk::read(&project.join(lock), 64 * 1024 * 1024).ok()?;
    let part = |c: char| c.is_ascii_alphanumeric() || "@/._-~".contains(c);
    let text = String::from_utf8_lossy(&text);
    // Such as `@vue/shared` or `@vue/shared@3.5.22`.
    let name = |word: &str| {
        let end = word.get(1..).and_then(|rest| rest.find('@'));
        word[..end.map_or(word.len(), |at| at + 1)].to_owned()
    };
    let words = text.split(|c| !part(c)).filter(|word| !word.is_empty());
    Some(Names(words.map(name).collect()))
}

/// The packages that `bun patch` put there for someone to edit, and that are no
/// longer like Bun's own copy of them. An edit can follow at once, and then its
/// date says nothing.
fn patched<'a>(around: &Path, packages: &'a Map<String, Value>) -> Vec<&'a str> {
    let Some(cache) = cache().filter(|dir| dir.is_dir()) else {
        return vec![];
    };
    // Every other package has the date of the copy it comes from.
    let written = |dir: &Path| {
        let about = dir.join("package.json").symlink_metadata();
        about.ok().map(|m| disk::written(&m))
    };
    let prepared = |place: &'a String| {
        let folder = around.join(place);
        let version = json(&folder.join("package.json")).ok()?;
        let name = place.rsplit("node_modules/").next()?;
        let copy = cache.join(format!("{name}@{}@@@1", version["version"].as_str()?));
        let own = written(&copy).is_some_and(|date| written(&folder) != Some(date));
        own.then_some((place.as_str(), folder, copy))
    };
    let prepared: Vec<_> = packages.keys().filter_map(prepared).collect();
    // Bun can also be set to write every package again. Nobody edits this many,
    // and reading them all would take a while.
    if prepared.len() > 20 {
        return vec![];
    }
    let prepared = prepared.into_iter();
    let changed = prepared.filter(|(_, one, other)| differs(one, other).unwrap_or(false));
    changed.map(|(name, ..)| name).collect()
}
/// Where Bun keeps the packages it downloaded.
fn cache() -> Option<PathBuf> {
    let set = |name| env::var_os(name).filter(|dir| !dir.is_empty());
    set("BUN_INSTALL_CACHE_DIR").map_or_else(
        || {
            let bun = set("BUN_INSTALL").map(PathBuf::from);
            let bun = bun.or_else(|| Some(env::home_dir()?.join(".bun")))?;
            Some(bun.join("install/cache"))
        },
        |dir| Some(dir.into()),
    )
}
/// Whether two copies of a package have other files. None when one can't be
/// read.
fn differs(one: &Path, other: &Path) -> Option<bool> {
    let files = |dir: &Path| -> Option<BTreeMap<PathBuf, u64>> {
        let walk = walkdir::WalkDir::new(dir).into_iter();
        // Another package can be inside this one's folder in an install.
        let walk = walk.filter_entry(|e| e.file_name() != "node_modules");
        let mut files = BTreeMap::new();
        for e in walk {
            let e = e.ok()?;
            if e.file_type().is_file() && e.file_name() != ".DS_Store" {
                let place = e.path().strip_prefix(dir).ok()?;
                files.insert(place.into(), e.metadata().ok()?.len());
            }
        }
        Some(files)
    };
    let theirs = files(other)?;
    if files(one)? != theirs {
        return Some(true);
    }
    for name in theirs.keys() {
        if disk::digest(&one.join(name)).ok()? != disk::digest(&other.join(name)).ok()? {
            return Some(true);
        }
    }
    Some(false)
}
