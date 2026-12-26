//! What the dates in an npm install say about files that came after it.
//!
//! npm keeps no list of a package's files, so nothing can say for sure where
//! each one came from. But npm writes a package in one go, and while it
//! installs it's always writing something somewhere. So a file that is far from
//! the rest of its package in time came from somewhere else. That stays true
//! after another install, which moves the date of npm's record forward and
//! leaves the packages that were there as they are.
use super::{Entry, Manifest, Map, Result, Time, Tree, Value, disk, edited, electron, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// npm's record of what it installed, inside `node_modules`.
const RECORD: &str = ".package-lock.json";
/// What to say when a file may not be npm's.
pub(crate) const UNSURE: &str =
    "A package file may have changed after the install. Reinstalling may need downloads.";
const SECOND: i128 = 1_000_000_000;
/// npm doesn't stop for this long while it writes a package, unless it has to
/// wait for the rest of the download. With a third of a processor to itself, it
/// stopped for 1.7 seconds at most.
pub(super) const PAUSE: i128 = 3 * SECOND;
/// Nor does the whole install, unless its connection stopped. After that it
/// also writes packages that it hadn't begun.
const LONG: i128 = 10 * SECOND;
/// npm gives up on a download that takes this long, and starts that package
/// again.
const TIMEOUT: i128 = 5 * 60 * SECOND;
/// The longest that npm may take to write one byte. The date of a file is from
/// when it was finished, so a large program looks later than the small files
/// around it. That can't clear a file, because it may as well be an edit from
/// then. It only means that Botmop can't be sure.
const BYTE: i128 = SECOND / 200_000;

/// Whether a package has files that came after npm had installed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Later {
    No,
    /// They can also be from the package's own install script, or from an
    /// install that had to wait for its connection.
    Perhaps,
    Yes,
}
struct File<'a> {
    package: &'a str,
    /// The package's description of itself, which npm always writes.
    described: bool,
    size: u64,
    /// When npm began to write it, as far as this knows, and when it was
    /// finished.
    from: i128,
    to: i128,
}
/// The package whose download has this file. One that came in another one's
/// download goes by that one.
pub(super) fn package<'a>(packages: &'a Map<String, Value>, place: &Path) -> Option<&'a str> {
    let mut around = place
        .ancestors()
        .filter_map(|p| packages.get_key_value(p.to_str()?));
    let (name, _) = around.find(|(_, record)| record["inBundle"] != true)?;
    Some(name)
}
/// Finder writes one when someone only looks at a folder, and Python the other
/// when a package's script runs node-gyp.
fn nobodys(e: &Entry) -> bool {
    finders(e) || compiled(&e.relative)
}
fn finders(e: &Entry) -> bool {
    e.relative.ends_with(".DS_Store")
}
/// Whether Python wrote this file, from a program beside it.
pub(super) fn compiled(rel: &Path) -> bool {
    rel.extension().is_some_and(|kind| kind == "pyc")
}
/// The files beside the packages, in places that only a person makes. Tools begin
/// the names of theirs with a dot.
pub(super) fn beside(
    found: &[Entry],
    packaged: impl Fn(&Path) -> bool,
) -> impl Iterator<Item = &Entry> {
    found.iter().filter(move |e| {
        let top = e.relative.iter().next().unwrap_or_default();
        let tools = top.as_encoded_bytes().starts_with(b".");
        !e.directory && e.link.is_none() && !tools && !nobodys(e) && !packaged(&e.relative)
    })
}
/// Whether an install made this link, from its place in a package. It has another
/// package or a command of one behind it. The packages themselves come without
/// links, so any other is somebody's own.
pub(super) fn linked(e: &Entry, below: &Path) -> bool {
    let packaged = |p: &Path| p == Path::new("") || p.iter().any(|part| part == "node_modules");
    e.link.is_some() && packaged(below)
}
/// Every file and link that is in a package, with that package. Electron's program
/// has a check of its own.
pub(super) fn packaged<'a, 'e>(
    packages: &'a Map<String, Value>,
    found: &'e [Entry],
) -> impl Iterator<Item = (&'a str, &'e Entry)> {
    // The files of a folder come one after the other.
    let mut last: Option<(&Path, Option<&'a str>)> = None;
    found.iter().filter_map(move |e| {
        if e.directory || finders(e) || electron::part(&e.relative).is_some() {
            return None;
        }
        // A link can be a package itself, so only the folder says which one it's in.
        let folder = e.relative.parent()?;
        let modules = Path::new("node_modules");
        let place = modules.join(&e.relative);
        let known = last.filter(|(of, _)| *of == folder);
        let look = || (folder, package(packages, &modules.join(folder)));
        let (_, package) = *last.insert(known.unwrap_or_else(look));
        let package = package?;
        (!linked(e, place.strip_prefix(package).ok()?)).then_some((package, e))
    })
}
/// The same by when each was finished.
fn files<'a>(packages: &'a Map<String, Value>, found: &[Entry]) -> Vec<File<'a>> {
    let file = |(package, e): (&'a str, &Entry)| {
        let to = nanoseconds(e.mtime);
        let place = Path::new("node_modules").join(&e.relative);
        File {
            package,
            described: place == Path::new(package).join("package.json"),
            size: e.size,
            from: to,
            to,
        }
    };
    let files = packaged(packages, found).filter(|(_, e)| !nobodys(e));
    let mut files: Vec<_> = files.map(file).collect();
    files.sort_by_key(|f| f.to);
    files
}
/// Give npm as long for each file as its size allows.
fn slowly(files: &mut [File]) {
    // It didn't begin with any of them before the package's first file.
    let mut first = BTreeMap::new();
    for f in &*files {
        first.entry(f.package).or_insert(f.to);
    }
    for f in &mut *files {
        f.from = (f.to - i128::from(f.size) * BYTE).max(first[f.package]);
    }
    files.sort_by_key(|f| f.from);
}
pub(super) fn nanoseconds((seconds, nanoseconds): Time) -> i128 {
    i128::from(seconds) * SECOND + i128::from(nanoseconds)
}
/// When writing began after each pause, with how long the pause was.
fn pauses<'a>(files: impl IntoIterator<Item = &'a File<'a>>) -> Vec<(i128, i128)> {
    let mut pauses = vec![];
    let mut end = None;
    for f in files {
        if let Some(end) = end.filter(|end| *end < f.from) {
            pauses.push((f.from, f.from - end));
        }
        end = end.max(Some(f.to));
    }
    pauses
}
fn longest<'a>(files: impl IntoIterator<Item = &'a File<'a>>) -> i128 {
    let pauses = pauses(files).into_iter();
    pauses.map(|(_, pause)| pause).max().unwrap_or(0)
}
/// The packages that can write files of their own. npm notes most of the ones
/// with an install script, and it also compiles a package that only has settings
/// for that.
fn scripted<'a>(packages: &'a Map<String, Value>, found: &[Entry]) -> BTreeSet<&'a str> {
    let noted = packages
        .iter()
        .filter(|(_, record)| record["hasInstallScript"] == true)
        .map(|(name, _)| Path::new(name).to_owned());
    let settings = found
        .iter()
        .filter(|e| e.relative.ends_with("binding.gyp"))
        .map(|e| Path::new("node_modules").join(&e.relative));
    noted
        .chain(settings)
        .filter_map(|place| package(packages, &place))
        .collect()
}
/// Whether any package in an npm install has a file that came later.
fn later(packages: &Map<String, Value>, found: &[Entry]) -> Later {
    let late = late(packages, &scripted(packages, found), found);
    let worst = late.into_iter().map(|(_, later)| later).max();
    worst.unwrap_or(Later::No)
}
/// The packages with files that can have come later, from their records by the
/// folder they are in and what is in `node_modules`. The scripted ones can write
/// files of their own.
pub(super) fn late<'a>(
    packages: &'a Map<String, Value>,
    scripted: &BTreeSet<&str>,
    found: &[Entry],
) -> Vec<(&'a str, Later)> {
    let mut files = files(packages, found);
    let mut all = apart(&files, scripted);
    // Is it still certain when npm had to wait for the large files?
    slowly(&mut files);
    let certain = apart(&files, scripted);
    for (name, later) in &mut all {
        *later = certain.get(name).map_or(Later::Perhaps, |sure| *sure);
    }
    all.into_iter().collect()
}
/// The packages with a file that is far from the rest.
fn apart<'a>(files: &[File<'a>], scripted: &BTreeSet<&str>) -> BTreeMap<&'a str, Later> {
    let mut owned: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for f in files {
        owned.entry(f.package).or_default().push(f);
    }
    // Between which long pauses of the whole install each package has files.
    // npm was at work when a whole package was written.
    let mut begins = pauses(files);
    begins.retain(|(_, pause)| *pause >= LONG);
    let spells = |own: &[&File]| -> BTreeSet<_> {
        let spell = |f: &&File| begins.partition_point(|(at, _)| *at <= f.to);
        own.iter().map(spell).collect()
    };
    let whole = owned.values().map(|own| spells(own));
    let whole: BTreeSet<_> = whole.filter(|own| own.len() == 1).flatten().collect();
    // What a script downloads can keep dates from before the install.
    let start = files.iter().filter(|f| f.described).map(|f| f.to).min();
    let later = |name: &str, own: &[&File]| {
        if scripted.contains(name) {
            let since = own.iter().copied().filter(|f| Some(f.to) >= start);
            return match longest(since) {
                PAUSE.. => Later::Perhaps,
                _ => Later::No,
            };
        }
        match longest(own.iter().copied()) {
            TIMEOUT.. => Later::Yes,
            _ if !spells(own).is_subset(&whole) => Later::Yes,
            PAUSE.. => Later::Perhaps,
            _ => Later::No,
        }
    };
    let all = owned.iter().map(|(name, own)| (*name, later(name, own)));
    all.filter(|(_, later)| *later != Later::No).collect()
}
/// The packages in npm's record.
fn packages(root: &Path) -> Result<Map<String, Value>> {
    match json(&root.join(RECORD))?["packages"].take() {
        Value::Object(packages) => Ok(packages),
        _ => anyhow::bail!("missing_install_record"),
    }
}
/// The same for an install that passed every other check.
pub(super) fn dates(root: &Path, m: &Manifest) -> Result<Later> {
    Ok(later(&packages(root)?, &m.entries))
}
/// The packages that npm put below a folder, by their places from there, and when
/// it was done. A workspace has one record for all of its folders.
pub(super) fn listed(
    t: &Tree,
    project: &Path,
    around: &Path,
) -> Result<(Map<String, Value>, i128)> {
    let root = t.path.join(project).join("node_modules");
    let folder = around.strip_prefix(project)?;
    let below = |(place, record): (String, Value)| {
        // The record also has the workspace's own projects.
        let place = Path::new(&place).strip_prefix(folder).ok()?;
        let packaged = place.starts_with("node_modules");
        packaged.then_some((place.to_str()?.to_owned(), record))
    };
    let listed = packages(&root)?.into_iter().filter_map(below).collect();
    let end = root.join(RECORD).symlink_metadata()?;
    Ok((listed, nanoseconds(disk::written(&end))))
}
/// The packages with a file that may not be npm's, and whether that is certain. A
/// worktree that goes takes the install along whatever is in it.
pub(super) fn changed<'a>(
    packages: &'a Map<String, Value>,
    end: i128,
    found: &[Entry],
) -> BTreeMap<&'a str, bool> {
    let scripted = scripted(packages, found);
    let late = late(packages, &scripted, found).into_iter();
    let mut changed: BTreeMap<_, _> = late
        .map(|(name, later)| (name, later == Later::Yes))
        .collect();
    let after = after(packages, end, found);
    // A copy of the whole folder can give every file a new date, also the record.
    // The dates in each package still say what came later.
    if !edited::most(after.len(), packages.len()) {
        changed.extend(
            after
                .iter()
                .map(|(name, _)| (*name, !scripted.contains(name))),
        );
    }
    changed
}
/// The packages with a file from after the end of the install.
pub(super) fn after<'a>(
    packages: &'a Map<String, Value>,
    end: i128,
    found: &[Entry],
) -> Vec<(&'a str, Later)> {
    let files = files(packages, found).into_iter();
    let names = files.filter(|f| f.to > end).map(|f| f.package);
    let names: BTreeSet<_> = names.collect();
    names.into_iter().map(|name| (name, Later::Yes)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an install says whose files were finished at these seconds. A
    /// package can have an install script, or come in another one's download.
    fn says(files: &[(&str, i64, u64)], marks: &[(&str, &str)]) -> Later {
        let mut packages = Map::new();
        for (file, ..) in files {
            let name = file.rsplit_once('/').unwrap().0;
            let mark = marks.iter().find(|(of, _)| *of == name);
            let mark = mark.map_or("version", |(_, mark)| mark);
            packages.insert(name.into(), serde_json::json!({ mark: true }));
        }
        let found: Vec<_> = files.iter().map(entry).collect();
        later(&packages, &found)
    }
    fn entry((file, second, size): &(&str, i64, u64)) -> Entry {
        Entry {
            relative: Path::new(file).strip_prefix("node_modules").unwrap().into(),
            directory: false,
            link: None,
            shared: false,
            outside: false,
            size: *size,
            mtime: (*second, 0),
            identity: disk::Identity {
                dev: 1,
                ino: 1,
                born: None,
            },
            digest: String::new(),
        }
    }
    const A: (&str, i64, u64) = ("node_modules/a/package.json", 100, 10);
    const B: (&str, i64, u64) = ("node_modules/b/package.json", 101, 10);

    /// npm links to the projects of a workspace, and lists them with the packages.
    #[test]
    fn a_link_counts_only_inside_a_package() {
        let link = |file| Entry {
            link: Some("elsewhere".into()),
            ..entry(&(file, 100, 9))
        };
        let mut packages = Map::new();
        for name in ["a", "web", "a/node_modules/web"] {
            packages.insert(format!("node_modules/{name}"), Value::Null);
        }
        let found = [
            entry(&A),
            link("node_modules/a/mine.js"),
            link("node_modules/a/node_modules/.bin/tool"),
            link("node_modules/a/node_modules/web"),
            link("node_modules/web"),
            entry(&("node_modules/web.txt", 100, 9)),
        ];
        let files = files(&packages, &found);
        assert!(files.len() == 2 && files.iter().all(|f| f.package == "node_modules/a"));
    }
    #[test]
    fn a_file_that_is_far_from_the_rest_of_its_package_is_not_from_npm() {
        let a = |second| ("node_modules/a/index.js", second, 10);
        assert_eq!(says(&[A, B, a(100)], &[]), Later::No);
        assert_eq!(says(&[A, B, a(102)], &[]), Later::No);
        // Too soon after the rest to be sure whose it is.
        assert_eq!(says(&[A, B, a(104)], &[]), Later::Perhaps);
        assert_eq!(says(&[A, B, a(112)], &[]), Later::Yes);
        // An older one was copied there with its date.
        assert_eq!(says(&[A, B, a(-9999)], &[]), Later::Yes);
        // A package that a later install added has all its files from then.
        let c = ("node_modules/c/package.json", 9999, 10);
        assert_eq!(says(&[A, B, a(100), c], &[]), Later::No);
        assert_eq!(says(&[A, B, a(5000), c], &[]), Later::Yes);
        assert_eq!(says(&[A, B, a(9999), c], &[]), Later::Yes);
        // When a connection stops, npm finishes that package beside others.
        let c = ("node_modules/c/package.json", 200, 10);
        assert_eq!(says(&[A, B, a(199), c], &[]), Later::Perhaps);
        assert_eq!(says(&[A, B, a(150), c], &[]), Later::Yes);
    }
    #[test]
    fn a_large_file_or_a_script_may_come_long_after_the_rest() {
        let program = |size| ("node_modules/a/program", 160, size);
        assert_eq!(says(&[A, B, program(30_000_000)], &[]), Later::Perhaps);
        // Even the size of TypeScript's or Next.js's own code.
        assert_eq!(says(&[A, B, program(9_000_000)], &[]), Later::Yes);
        assert_eq!(says(&[A, B, program(1_000)], &[]), Later::Yes);
        let script = ("node_modules/a", "hasInstallScript");
        assert_eq!(says(&[A, B, program(1_000)], &[script]), Later::Perhaps);
        let soon = |second| ("node_modules/a/build.node", second, 1_000);
        assert_eq!(says(&[A, B, soon(104)], &[script]), Later::Perhaps);
        assert_eq!(says(&[A, B, soon(102)], &[script]), Later::No);
        // What a script downloads can have dates from when it was made.
        let old = ("node_modules/a/build.node", -9999, 1_000);
        assert_eq!(says(&[A, B, old], &[script]), Later::No);
        assert_eq!(says(&[A, B, old], &[]), Later::Yes);
        // npm also compiles a package that only has settings for that.
        let gyp = ("node_modules/a/binding.gyp", 100, 10);
        assert_eq!(says(&[A, B, gyp, program(1_000)], &[]), Later::Perhaps);
        // Python and Finder leave files that are nobody's.
        let python = ("node_modules/a/x.cpython-311.pyc", 160, 10);
        let finder = ("node_modules/a/.DS_Store", 160, 10);
        assert_eq!(says(&[A, B, python, finder], &[]), Later::No);
        // A package that came in another one's download goes by that one.
        let inner = ("node_modules/a/node_modules/c/build.node", 160, 1_000);
        let bundled = ("node_modules/a/node_modules/c", "inBundle");
        assert_eq!(says(&[A, B, inner], &[]), Later::No);
        assert_eq!(says(&[A, B, inner], &[bundled]), Later::Yes);
    }
}
