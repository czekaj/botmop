//! What may be someone's own in an install.
//!
//! The next install brings the packages back, but not what someone changed in
//! one or put beside them. Only npm and pnpm write down which packages they
//! installed, and only pnpm knows the files of each. For the others this goes by
//! the lockfile and by dates. It looks for whatever a copy should have, so a
//! wrong guess costs some space for a while.
use super::{
    electron::{self, Program},
    json,
    npm::{self, Later},
    pnpm,
};
use crate::{
    disk::{self, Entry},
    git::Tree,
};
use serde_json::{Map, Value};
use std::{
    cmp::Reverse,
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
}
/// What a search through an install found.
#[derive(Default)]
pub(crate) struct Found {
    /// What a copy should have.
    pub own: Vec<Own>,
    /// Something else in there can be someone's own as well, and nothing says
    /// what.
    pub unsure: bool,
    /// What someone changed in there may be missing from the copy. A page that
    /// asks to confirm a removal has to say so.
    pub left_out: bool,
}

enum Manager {
    /// pnpm, with links to the packages. Their files are for its store to
    /// confirm.
    Links,
    /// pnpm with `nodeLinker: hoisted`, which puts the packages themselves there.
    Hoisted,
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
            if hoisted(&dir) {
                Manager::Hoisted
            } else {
                Manager::Links
            }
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

/// Whether pnpm put the packages themselves in there.
fn hoisted(project: &Path) -> bool {
    let record = project.join("node_modules/.modules.yaml");
    let text = disk::read(&record, 64 * 1024 * 1024).unwrap_or_default();
    // Some versions write it as JSON.
    let mut text = String::from_utf8_lossy(&text).into_owned();
    text.retain(|c| !"\"' ".contains(c));
    text.contains("nodeLinker:hoisted")
}
/// Nobody changes this many packages, and most of an install with them. It was
/// something else, such as a lockfile from another install.
pub(super) fn most(some: usize, all: usize) -> bool {
    some > 20 && some * 2 > all
}

/// What may be someone's own in this `node_modules`, from what is in it. Only a
/// removal is worth `reading` the program that Electron downloaded, or every
/// package that Bun wrote again.
pub(crate) fn search(t: &Tree, install: &Path, found: &[Entry], reading: bool) -> Found {
    look(t, install, found, reading).unwrap_or_else(|| Found {
        own: vec![],
        // Nothing says which packages belong there.
        unsure: npm::beside(found, |_| false).next().is_some(),
        left_out: false,
    })
}
fn look(t: &Tree, install: &Path, found: &[Entry], reading: bool) -> Option<Found> {
    let around = install.parent()?;
    let (project, manager) = filled(t, install)?;
    let dir = t.path.join(project);
    let there = described(found);
    let all = there.len();
    let mut packages = Map::new();
    let mut changed = BTreeMap::new();
    let mut compared = BTreeMap::new();
    let (mut unsure, mut left_out) = (false, false);
    let note = |name: &str, later| {
        let place = around.join(name);
        let sure = later == Later::Yes && !writes(&t.path.join(&place));
        (place, sure)
    };
    match manager {
        Manager::Links => (),
        Manager::Npm => {
            let (listed, end) = npm::listed(t, project, around).ok()?;
            packages = listed;
            changed = (npm::changed(&packages, end, found).into_iter())
                .map(|(name, sure)| (around.join(name), sure))
                .collect();
        }
        Manager::Hoisted => {
            // The files have their dates from pnpm's store, so only the end of the
            // install says something about them.
            let end = pnpm::end(&dir.join("node_modules")).ok()?;
            unsure = all > 0;
            (packages, _) = asked(there, &dir.join("pnpm-lock.yaml"));
            let after = npm::after(&packages, npm::nanoseconds(end), found);
            changed = (after.into_iter())
                .map(|(name, later)| note(name, later))
                .collect();
        }
        Manager::Unlisted => {
            let bun = bun(&dir);
            let lock = if bun { "bun.lock" } else { "yarn.lock" };
            let fits;
            (packages, fits) = asked(there, &dir.join(lock));
            unsure = !fits;
            let late = npm::late(&packages, &BTreeSet::new(), found);
            changed = (late.into_iter())
                .map(|(name, later)| note(name, later))
                .collect();
            let cache = cache().filter(|dir| bun && dir.is_dir());
            let folder = t.path.join(around);
            // Only a removal is worth reading all of them.
            let limit = if reading { usize::MAX } else { 20 };
            let edits = cache.map(|cache| patched(&cache, &folder, &packages, limit));
            let (edits, unread) = edits.unwrap_or_default();
            // The copy has none of them when most of the install differs. Nobody
            // may promise one while the unread ones can still make it that many.
            left_out = most(edits.len() + unread, all);
            compared = (edits.into_iter())
                .map(|(name, later)| note(name, later))
                .map(|(place, sure)| (place, sure && !left_out))
                .collect();
        }
    }
    let packaged = |rel: &Path| npm::package(&packages, &Path::new("node_modules").join(rel));
    let mut beside = BTreeMap::new();
    for e in npm::beside(found, |rel| packaged(rel).is_some()) {
        let mut parts = e.relative.iter();
        let mut place = install.join(parts.next()?);
        let scope = e.relative.as_os_str().as_encoded_bytes()[0] == b'@';
        place.extend(parts.next().filter(|_| scope));
        beside.insert(place, true);
    }
    if most(beside.len(), all) {
        // The list is from another install, and so is its date.
        beside.clear();
        changed.clear();
        compared.clear();
        (unsure, left_out) = (true, true);
    }
    let (mut changed, whole) = both(changed, compared, all);
    unsure |= !whole;
    left_out |= !whole;
    changed.append(&mut beside);
    // pnpm's store confirms the files of a package that it only links to.
    let programs = match manager {
        Manager::Links => BTreeMap::new(),
        _ => electron::programs(found),
    };
    for (place, files) in programs {
        match electron::program(&t.path.join(install), place, &files, reading) {
            Ok(Program::Own) => {}
            Ok(Program::Changed) => drop(changed.insert(install.join(place), true)),
            // Nothing says whose a file in there is. The program is a lot to copy,
            // and hardly ever someone's own.
            Ok(Program::Unknown) | Err(_) => (unsure, left_out) = (true, true),
        }
    }
    let own = changed.into_iter().map(|(place, sure)| Own { place, sure });
    let own: Vec<_> = own.collect();
    // A build can put packages in a folder of its own, as Next.js does to run
    // without the rest. That isn't an install, and the next build makes it again.
    let member = || {
        let about = t.path.join(around).join("package.json");
        project == around || t.tracked(&about).is_ok()
    };
    if (unsure || left_out || !own.is_empty()) && !member() {
        return Some(Found::default());
    }
    Some(Found {
        own,
        unsure,
        left_out,
    })
}

/// Put together the packages that their dates gave away and those that differ
/// from Bun's copies, each with whether that is certain. When one of the two has
/// most of the install, it says nothing about what someone changed. The other
/// one still does, and then this isn't all of it.
fn both(
    dated: BTreeMap<PathBuf, bool>,
    compared: BTreeMap<PathBuf, bool>,
    all: usize,
) -> (BTreeMap<PathBuf, bool>, bool) {
    let mut changed = BTreeMap::new();
    let mut whole = true;
    for found in [dated, compared] {
        if most(found.len(), all) {
            whole = false;
            continue;
        }
        for (place, sure) in found {
            *changed.entry(place).or_default() |= sure;
        }
    }
    (changed, whole)
}
/// The packages of an install that its lockfile asks for, and true. When the
/// lockfile is from another install, that is all of them, and false.
fn asked(there: Map<String, Value>, lock: &Path) -> (Map<String, Value>, bool) {
    let Some(listed) = names(lock) else {
        return (there, true);
    };
    let mut known = there.clone();
    known.retain(|place, _| listed.has(place));
    if known.len() * 2 < there.len() {
        return (there, false);
    }
    (known, true)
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
pub(crate) fn package(folder: &Path) -> bool {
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
/// The names of the packages that a lockfile asks for. None when it can't be
/// read, as with the one that Bun wrote before 1.2.
fn names(lock: &Path) -> Option<Names> {
    let text = disk::read(lock, 64 * 1024 * 1024).ok()?;
    let part = |c: char| c.is_ascii_alphanumeric() || "@/._-~".contains(c);
    let text = String::from_utf8_lossy(&text);
    // Such as `@vue/shared` or `@vue/shared@3.5.22`.
    let name = |word: &str| {
        // pnpm 8 begins each of them with a slash.
        let word = word.trim_start_matches('/');
        let end = word.get(1..).and_then(|rest| rest.find('@'));
        word[..end.map_or(word.len(), |at| at + 1)].to_owned()
    };
    let words = text.split(|c| !part(c)).filter(|word| !word.is_empty());
    Some(Names(words.map(name).collect()))
}

/// The packages that `bun patch` put there for someone to edit, and that are no
/// longer like Bun's own copy of them. An edit can follow at once, and then its
/// date says nothing. This reads no more packages than the limit, and says how
/// many are left.
fn patched<'a>(
    cache: &Path,
    around: &Path,
    packages: &'a Map<String, Value>,
    limit: usize,
) -> (Vec<(&'a str, Later)>, usize) {
    // It can be behind a link, such as one to another disk.
    let Ok(cache) = cache.canonicalize() else {
        return (vec![], 0);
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
        // A disk that keeps only the seconds can have both in the same one.
        let own = written(&copy).is_some_and(|date| date.1 == 0 || written(&folder) != Some(date));
        own.then_some((place.as_str(), folder, copy))
    };
    let mut prepared: Vec<_> = packages.keys().filter_map(prepared).collect();
    // Bun writes every package again when it can't share the files of its cache,
    // as on another disk. Reading them all would take a while, and one that
    // someone patched came last. One that has the same date as its copy
    // is here only because the disk keeps no more than the seconds, so it comes
    // after those.
    prepared.sort_by_cached_key(|(_, folder, copy)| {
        let date = written(folder);
        (date == written(copy), Reverse(date))
    });
    let unread = prepared.len().saturating_sub(limit);
    let prepared = prepared.into_iter().take(limit);
    let changed = prepared.filter_map(|(name, one, other)| {
        // One that can't be read may well have an edit.
        let later = differs(&one, &other).map_or(Later::Perhaps, |differs| match differs {
            true => Later::Yes,
            false => Later::No,
        });
        (later != Later::No).then_some((name, later))
    });
    (changed.collect(), unread)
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
    // Each with its size, and where it leads if it's a link.
    let files = |dir: &Path| -> Option<BTreeMap<PathBuf, (u64, Option<PathBuf>)>> {
        let walk = walkdir::WalkDir::new(dir).into_iter();
        // Another package can be inside this one's folder in an install.
        let walk = walk.filter_entry(|e| e.file_name() != "node_modules");
        let mut files = BTreeMap::new();
        for e in walk {
            let e = e.ok()?;
            if !e.file_type().is_dir() && e.file_name() != ".DS_Store" {
                let place = e.path().strip_prefix(dir).ok()?;
                let link = e.path_is_symlink().then(|| e.path().read_link());
                let about = (e.metadata().ok()?.len(), link.transpose().ok()?);
                files.insert(place.into(), about);
            }
        }
        Some(files)
    };
    let theirs = files(other)?;
    if files(one)? != theirs {
        return Some(true);
    }
    for (name, _) in theirs.iter().filter(|(_, (_, link))| link.is_none()) {
        if disk::digest(&one.join(name)).ok()? != disk::digest(&other.join(name)).ok()? {
            return Some(true);
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool can change every package, or Botmop can't read Bun's copies. An
    /// edit that its date gives away still shows.
    #[test]
    fn too_many_changes_of_one_kind_do_not_hide_the_other() {
        let some = |of: std::ops::Range<usize>, sure| -> BTreeMap<_, _> {
            of.map(|k| (PathBuf::from(format!("p{k}")), sure)).collect()
        };
        let (one, most) = (some(7..8, true), some(0..30, false));
        let none = BTreeMap::new;
        for (dated, compared, changed, whole) in [
            (&one, &most, &one, false),
            (&most, &one, &one, false),
            (&most, &most, &none(), false),
            (&none(), &one, &one, true),
            // What is certain stays certain.
            (&one, &some(7..8, false), &one, true),
            (&some(7..8, false), &one, &one, true),
        ] {
            let found = both(dated.clone(), compared.clone(), 40);
            assert_eq!(found, (changed.clone(), whole));
        }
    }
    /// Bun can have written every package again, and not only the one that
    /// someone patched.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn an_edit_shows_when_every_package_differs_in_date_from_the_cache() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{Duration, UNIX_EPOCH},
        };
        let tmp = crate::disposable::folder().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let (cache, project) = (tmp.join("cache"), tmp.join("project"));
        let mut packages = Map::new();
        for k in 0..30 {
            let place = format!("node_modules/p{k}");
            for (folder, later) in [
                (cache.join(format!("p{k}@1.0.0@@@1")), 0),
                (project.join(&place), if k == 7 { 60 } else { 10 }),
            ] {
                fs::create_dir_all(&folder).unwrap();
                fs::write(folder.join("index.js"), "theirs").unwrap();
                let about = folder.join("package.json");
                fs::write(&about, r#"{"version":"1.0.0"}"#).unwrap();
                let date = about.metadata().unwrap().modified().unwrap();
                let file = fs::File::options().write(true).open(&about).unwrap();
                file.set_modified(date + Duration::from_secs(later))
                    .unwrap();
            }
            packages.insert(place, Value::Null);
        }
        let patched = |cache: &Path, limit| patched(cache, &project, &packages, limit);
        assert_eq!(patched(&cache, 20), (vec![], 10));
        // Someone can have moved the cache and left a link to it.
        let linked = tmp.join("linked");
        std::os::unix::fs::symlink(&cache, &linked).unwrap();
        let p7 = project.join("node_modules/p7");
        let changed = [("node_modules/p7", Later::Yes)];
        for (file, text) in [
            ("index.js", "theirs"),
            ("index.js", "edited"),
            ("mine.js", "mine"),
        ] {
            fs::write(p7.join(file), text).unwrap();
            let own = if text == "theirs" { &[][..] } else { &changed };
            for cache in [&cache, &linked] {
                assert_eq!(patched(cache, 20), (own.to_vec(), 10), "{text}");
            }
        }
        // On a disk that keeps only the seconds, the install and the patch can
        // be from the same one. Packages that came later don't take the place of
        // one that differs in date, and a removal looks at all of them.
        for (theirs, mine, limit) in [(30, 30, 20), (0, 1, 20), (0, 0, 30)] {
            for k in 0..30 {
                let (theirs, mine) = if k == 7 { (theirs, mine) } else { (k, k) };
                for (folder, second) in [
                    (cache.join(format!("p{k}@1.0.0@@@1")), theirs),
                    (project.join(format!("node_modules/p{k}")), mine),
                ] {
                    let about = folder.join("package.json");
                    let file = fs::File::options().write(true).open(&about).unwrap();
                    let date = UNIX_EPOCH + Duration::from_secs(1_800_000_000 + second);
                    file.set_modified(date).unwrap();
                }
            }
            assert_eq!(patched(&cache, limit), (changed.to_vec(), 30 - limit));
        }
        fs::remove_file(p7.join("mine.js")).unwrap();
        fs::write(p7.join("index.js"), "theirs").unwrap();
        assert_eq!(patched(&cache, 30), (vec![], 0));
        // Nobody can tell what is in this one.
        let locked = fs::Permissions::from_mode(0o0);
        fs::set_permissions(p7.join("index.js"), locked).unwrap();
        let perhaps = vec![("node_modules/p7", Later::Perhaps)];
        assert_eq!(patched(&cache, 30), (perhaps, 0));
    }
}
