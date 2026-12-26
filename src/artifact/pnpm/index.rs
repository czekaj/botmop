//! pnpm's index of its store lists every file of each package it unpacked,
//! with its size, the hash of its contents and when pnpm last checked it. pnpm 10
//! writes a JSON file for each package. Later versions have an SQLite database,
//! `index.db`, that any pnpm on the computer may be writing to.
//!
//! SQLite can't open such a database without either taking a lock and making
//! files beside it, or leaving out what pnpm wrote last. So this reads the two
//! files itself, only ever as plain files opened for reading: the pages of the
//! database, and over them the newer ones in `index.db-wal`. The layout is
//! fixed and documented at <https://sqlite.org/fileformat2.html>.
//!
//! Each row is about one download, named by the hash of its contents, so an
//! older row is as good as the newest. Anything that doesn't read as expected
//! gives no answer, and never a wrong one that would let a file go.
use crate::disk;
use serde_json::{Map, Value};
use std::{
    cell::{self, OnceCell},
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

/// The most that pnpm's newest writes may hold. It moves them into the
/// database at about 40 MB.
const NEWEST: u64 = 256 * 1024 * 1024;
/// The most the list of one package's files may hold.
const ROW: usize = 64 * 1024 * 1024;
/// The most that the name of a row may hold. A package's name and version with
/// the hash of its download take a few hundred bytes.
const NAME: usize = 64 * 1024;
/// The most memory that the names of all rows may take. Those of 100,000
/// packages take about 15 MB.
const NAMES: usize = 64 * 1024 * 1024;
/// The most pages from the top of a table down to a row.
const DEPTH: usize = 32;
/// The most values inside each other in a row.
const NESTED: usize = 64;
/// The most memory that the lists of one package's files may take once they're
/// unpacked. A few bytes can stand for a large object, and thousands of them
/// for thousands. A package with 100,000 files takes about 100 MB.
const ROOM: usize = 256 * 1024 * 1024;
/// The most that the lists of all packages may take, enough for an install of
/// two million files.
const LISTS: usize = 2 * 1024 * 1024 * 1024;
/// What an object takes besides its names and values.
const OBJECT: usize = 640;

/// What a file of a package can hold.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Contents {
    pub(super) size: u64,
    /// Their SHA-512, in hexadecimal.
    pub(super) hash: String,
    /// When pnpm last made sure that the store's file has them, in milliseconds.
    /// pnpm 12 doesn't say so for what a script or a patch changed.
    pub(super) checked: Option<u64>,
}
impl Contents {
    fn of(file: &Value) -> Option<Self> {
        let size = file["size"].as_f64();
        let size = size.filter(|n| *n >= 0.0 && n.fract() == 0.0)?;
        // pnpm 10 writes the hash as a lockfile does.
        let checksum = || hexadecimal(file["integrity"].as_str()?);
        let hash = file["digest"].as_str().map(str::to_owned);
        Some(Self {
            size: size as u64,
            hash: hash.or_else(checksum).unwrap_or_default(),
            checked: file["checkedAt"].as_f64().map(|at| at as u64),
        })
    }
}
/// The hash in a checksum such as `sha512-…`, in hexadecimal.
fn hexadecimal(checksum: &str) -> Option<String> {
    let text = checksum.strip_prefix("sha512-")?.strip_suffix("==")?;
    let six = |b| match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let (mut bytes, mut held, mut bits) = (vec![], 0_u32, 0);
    for b in text.bytes() {
        held = held << 6 | u32::from(six(b)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits) as u8);
            held &= (1 << bits) - 1;
        }
    }
    (bytes.len() == 64).then(|| crate::hex(&bytes))
}

/// The files that pnpm unpacked for a package.
#[derive(Debug, Default)]
pub(super) struct Listing {
    /// Each file by its path in the package, with what it can hold: as
    /// downloaded, and as the package's own scripts or a patch left it.
    files: BTreeMap<String, BTreeSet<Contents>>,
    /// pnpm recorded what scripts or a patch changed in the package.
    pub(super) recorded: bool,
    /// The package runs scripts when it is installed, and pnpm recorded no
    /// change.
    pub(super) unrecorded: bool,
}
impl Listing {
    /// What the package's file with this path and size can hold. Nothing when it
    /// has no such file. `same` is for `others`.
    pub(super) fn holds(
        &self,
        path: &str,
        size: u64,
        same: impl Fn(&str) -> bool,
    ) -> Vec<Contents> {
        let own = self.files.get(path).into_iter().flatten();
        let own: Vec<_> = own.filter(|c| c.size == size).cloned().collect();
        if own.is_empty() {
            return self.others(path, size, same);
        }
        own
    }
    /// The same by the names that differ from this one only in case. Where those
    /// are one file, it has the first one's name and the last one's contents.
    /// `same` says whether another name leads to it.
    pub(super) fn others(
        &self,
        path: &str,
        size: u64,
        same: impl Fn(&str) -> bool,
    ) -> Vec<Contents> {
        let other = |name: &str| name != path && name.eq_ignore_ascii_case(path) && same(name);
        let files = self.files.iter().filter(|(name, _)| other(name));
        let all = files.flat_map(|(_, all)| all);
        all.filter(|c| c.size == size).cloned().collect()
    }
    /// The hashes that this file can have.
    pub(super) fn hashes(&self, path: &str) -> impl Iterator<Item = &str> {
        let files = self.files.get(path).into_iter().flatten();
        files.map(|c| c.hash.as_str())
    }
    fn read(row: &[u8], room: &mut usize) -> Option<Self> {
        Self::of(&Unpack::all(row, room)?)
    }
    fn of(row: &Value) -> Option<Self> {
        let mut found = Self::default();
        found.add(row["files"].as_object()?)?;
        let changes = row["sideEffects"].as_object();
        for change in changes.into_iter().flat_map(Map::values) {
            if let Some(added) = change["added"].as_object() {
                found.add(added)?;
            }
        }
        // As pnpm tells whether a package has scripts to run.
        let scripts = &row["manifest"]["scripts"];
        let runs = ["preinstall", "install", "postinstall"]
            .iter()
            .any(|name| scripts[name].is_string());
        let native = |name: &String| name == "binding.gyp" || name.starts_with(".hooks/");
        let builds = row["requiresBuild"] == true || runs || found.files.keys().any(native);
        found.recorded = changes.is_some_and(|changes| !changes.is_empty());
        found.unrecorded = builds && !found.recorded;
        Some(found)
    }
    fn add(&mut self, files: &Map<String, Value>) -> Option<()> {
        for (path, file) in files {
            let files = self.files.entry(path.clone()).or_default();
            files.insert(Contents::of(file)?);
        }
        Some(())
    }
    /// Add what another row says about the same package.
    fn join(&mut self, other: Self) {
        for (path, files) in other.files {
            self.files.entry(path).or_default().extend(files);
        }
        self.recorded |= other.recorded;
        self.unrecorded |= other.unrecorded;
    }
}

/// Every file of a package with what it holds.
pub(super) type Whole = BTreeMap<String, Contents>;
/// The package as it was downloaded, and as each of these patches left it, as far
/// as pnpm recorded that.
fn versions(row: &Value, patches: &BTreeSet<String>) -> Option<Vec<Whole>> {
    let whole = |files: &Value| -> Option<Whole> {
        let files = files.as_object()?.iter();
        let files = files.map(|(path, file)| Some((path.clone(), Contents::of(file)?)));
        files.collect()
    };
    let first = whole(&row["files"])?;
    let mut all = vec![first.clone()];
    for (made, change) in row["sideEffects"].as_object().into_iter().flatten() {
        // Such as `linux;x64;node24;patch=<hash>`.
        let patch = made.split(';').find_map(|part| part.strip_prefix("patch="));
        if !patch.is_some_and(|hash| patches.contains(hash)) {
            continue;
        }
        let mut files = first.clone();
        for gone in change["deleted"].as_array().into_iter().flatten() {
            files.remove(gone.as_str()?);
        }
        if change["added"].is_object() {
            files.extend(whole(&change["added"])?);
        }
        all.push(files);
    }
    Some(all)
}

/// What a store says about its packages.
pub(super) enum Store {
    Old(Files),
    New(Index),
}
impl Store {
    /// The lists in this version's folder of a store, such as `store/v11`.
    pub(super) fn open(store: &Path) -> Option<Self> {
        let old = store.join("index");
        if store.ends_with("v10") && old.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            let packages = OnceCell::new();
            return Some(Self::Old(Files { at: old, packages }));
        }
        Index::open(store).map(Self::New)
    }
    /// The files of a package such as `vue@3.5.22`, from the download with
    /// this checksum.
    pub(super) fn listed(&self, integrity: &str, package: &str) -> Option<Listing> {
        match self {
            Self::Old(files) => Listing::of(&Files::row(&files.place(integrity, package)?)?),
            Self::New(index) => index.listed(integrity, package),
        }
    }
    /// The files of a package that no lockfile lists any more, so nothing
    /// says which download it came from. Any that the store has will do.
    pub(super) fn earlier(&self, package: &str) -> Option<Listing> {
        match self {
            Self::Old(files) => files.earlier(package),
            Self::New(index) => index.earlier(package),
        }
    }
    /// The package from this download, and as each of these patches left it.
    pub(super) fn versions(
        &self,
        integrity: &str,
        package: &str,
        patches: &BTreeSet<String>,
    ) -> Option<Vec<Whole>> {
        let row = match self {
            Self::Old(files) => Files::row(&files.place(integrity, package)?),
            Self::New(index) => Unpack::all(&index.row(integrity, package)?, &mut { ROOM }),
        };
        versions(&row?, patches)
    }
}

/// The index of pnpm 10, a folder with a file for each package, such as
/// `05/7ab9…-esbuild@0.25.0.json`. Its name begins with the first half of the
/// download's checksum.
pub(super) struct Files {
    at: PathBuf,
    /// Those of each package, by its name and version.
    packages: OnceCell<Option<BTreeMap<String, Vec<PathBuf>>>>,
}
impl Files {
    /// How a file name has a package's name and version.
    fn name(package: &str) -> String {
        package.replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "+")
    }
    fn place(&self, integrity: &str, package: &str) -> Option<PathBuf> {
        let hash = hexadecimal(integrity)?;
        let file = format!("{}-{}.json", &hash[2..64], Self::name(package));
        Some(self.at.join(&hash[..2]).join(file))
    }
    fn row(place: &Path) -> Option<Value> {
        serde_json::from_slice(&disk::read(place, ROW as u64).ok()?).ok()
    }
    fn earlier(&self, package: &str) -> Option<Listing> {
        let packages = self.packages.get_or_init(|| self.packages());
        let mut all = Listing::default();
        for place in packages.as_ref()?.get(&Self::name(package))? {
            all.join(Listing::of(&Self::row(place)?)?);
        }
        Some(all)
    }
    fn packages(&self) -> Option<BTreeMap<String, Vec<PathBuf>>> {
        let mut packages: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for folder in fs::read_dir(&self.at).ok()? {
            for file in fs::read_dir(folder.ok()?.path()).into_iter().flatten() {
                let place = file.ok()?.path();
                let name = place.file_name()?.to_str()?;
                let package = name.get(62..).and_then(|rest| rest.strip_prefix('-'));
                if let Some(package) = package.and_then(|rest| rest.strip_suffix(".json")) {
                    packages.entry(package.into()).or_default().push(place);
                }
            }
        }
        Some(packages)
    }
}

/// The index of later versions.
pub(super) struct Index {
    pages: Pages,
    /// Where the lists of files start.
    rows: u32,
    /// Where the other names of those rows start, in an index that has some.
    aliases: Option<u32>,
    /// The rows of each package, by its name and version. Nothing when they
    /// can't be read, so that no later package tries again.
    packages: OnceCell<Option<Packages>>,
    /// How much more memory its lists may take.
    room: cell::Cell<usize>,
}
type Packages = BTreeMap<String, Vec<Vec<u8>>>;
impl Index {
    fn open(store: &Path) -> Option<Self> {
        let pages = Pages::open(&store.join("index.db"))?;
        let tables = pages.tables()?;
        Some(Self {
            rows: *tables.get("package_index")?,
            aliases: tables.get("package_index_alias").copied(),
            pages,
            packages: OnceCell::new(),
            room: cell::Cell::new(LISTS),
        })
    }
    fn listed(&self, integrity: &str, package: &str) -> Option<Listing> {
        self.list([self.row(integrity, package)])
    }
    fn row(&self, integrity: &str, package: &str) -> Option<Vec<u8>> {
        let key = format!("{integrity}\t{package}");
        self.pages.find(self.rows, key.as_bytes()).or_else(|| {
            let other = self.pages.find(self.aliases?, key.as_bytes())?;
            self.pages.find(self.rows, &other)
        })
    }
    fn earlier(&self, package: &str) -> Option<Listing> {
        let packages = self.packages.get_or_init(|| self.packages());
        let keys = packages.as_ref()?.get(package)?;
        self.list(keys.iter().map(|key| self.pages.find(self.rows, key)))
    }
    /// The files in all of these rows, unless one can't be read.
    fn list(&self, rows: impl IntoIterator<Item = Option<Vec<u8>>>) -> Option<Listing> {
        let most = ROOM.min(self.room.get());
        let mut room = most;
        let mut all = Listing::default();
        let read = rows.into_iter().try_for_each(|row| {
            all.join(Listing::read(&row?, &mut room)?);
            Some(())
        });
        self.room.set(self.room.get() - (most - room));
        read.map(|()| all)
    }
    fn packages(&self) -> Option<Packages> {
        let mut packages = Packages::new();
        for key in self.pages.keys(self.rows, NAMES)? {
            let name = std::str::from_utf8(&key).ok()?.split_once('\t')?.1;
            packages.entry(name.into()).or_default().push(key);
        }
        Some(packages)
    }
}

/// The pages of an SQLite database.
struct Pages {
    file: File,
    size: usize,
    /// How much of a page SQLite fills.
    usable: usize,
    /// What was written since the database last took it in, and where each
    /// page is in it.
    newest: Vec<u8>,
    newer: BTreeMap<u32, usize>,
}
/// One row of a table, or one that parts the pages below it.
struct Cell<'a> {
    /// The page with the rows before this one.
    before: Option<u32>,
    length: usize,
    /// The start of the row. The rest is on pages of its own.
    start: &'a [u8],
    rest: Option<u32>,
}
impl Pages {
    fn open(path: &Path) -> Option<Self> {
        let file = disk::regular_file(path).ok()?;
        let mut head = [0; 100];
        file.read_exact_at(&mut head, 0).ok()?;
        let size = match u16::from_be_bytes(head[16..18].try_into().ok()?) {
            1 => 65536,
            n => usize::from(n),
        };
        let usable = size - usize::from(head[20]).min(size);
        if !head.starts_with(b"SQLite format 3\0")
            || !(512..=65536).contains(&size)
            || !size.is_power_of_two()
            || usable < 480
        {
            return None;
        }
        let newest = path.with_file_name("index.db-wal");
        let newest = if disk::vacant(&newest) {
            vec![]
        } else {
            disk::read(&newest, NEWEST).ok()?
        };
        Some(Self {
            newer: newer(&newest, size),
            file,
            size,
            usable,
            newest,
        })
    }
    fn page(&self, page: u32) -> Option<Vec<u8>> {
        if let Some(at) = self.newer.get(&page) {
            return Some(self.newest.get(*at..at + self.size)?.to_vec());
        }
        let mut bytes = vec![0; self.size];
        let at = u64::from(page.checked_sub(1)?) * self.size as u64;
        self.file.read_exact_at(&mut bytes, at).ok()?;
        Some(bytes)
    }
    /// Each table by its name, with the page it starts at. pnpm makes only a
    /// few, so they fit on the first page.
    fn tables(&self) -> Option<BTreeMap<String, u32>> {
        let first = self.page(1)?;
        // The keys are read as UTF-8. A new database notes that with its first
        // table, which may be among the newest writes.
        if number(&first, 56)? != 1 {
            return None;
        }
        let (cells, _) = self.cells(&first, 100, 13)?;
        let mut found = BTreeMap::new();
        for cell in cells {
            let row = self.whole(&cell, cell.length, NAME)?;
            let values = values(&row)?;
            let [kind, name, _, start, ..] = values[..] else {
                return None;
            };
            if kind == b"table" {
                let start = start.iter().fold(0, |n, b| n << 8 | u32::from(*b));
                found.insert(String::from_utf8(name.into()).ok()?, start);
            }
        }
        Some(found)
    }
    /// The rows on a page of a table, and the page with the rows after them.
    /// The table is one sorted by its key, or else the list of tables, whose
    /// one page starts `at` a later place and is of another `kind`.
    fn cells<'a>(
        &self,
        page: &'a [u8],
        at: usize,
        kind: u8,
    ) -> Option<(Vec<Cell<'a>>, Option<u32>)> {
        let listed = kind == 13;
        let inner = !listed && page.get(at)? == &2;
        if !inner && page.get(at)? != &kind {
            return None;
        }
        let two =
            |at: usize| Some(usize::from(*page.get(at)?) << 8 | usize::from(*page.get(at + 1)?));
        let count = two(at + 3)?;
        let after = if inner {
            Some(number(page, at + 8)?)
        } else {
            None
        };
        let first = at + if inner { 12 } else { 8 };
        // How much of a row stays on its page.
        let least = (self.usable - 12) * 32 / 255 - 23;
        let most = if listed {
            self.usable - 35
        } else {
            (self.usable - 12) * 64 / 255 - 23
        };
        let mut cells = vec![];
        // The head of the page and each row have a place of their own on it.
        let mut places = vec![(0, first + 2 * count)];
        for i in 0..count {
            let start = two(first + 2 * i)?;
            let mut rest = page.get(start..self.usable)?;
            let mut before = None;
            if inner {
                before = Some(number(rest, 0)?);
                rest = &rest[4..];
            }
            let length = usize::try_from(varint(&mut rest)?).ok()?;
            if listed {
                varint(&mut rest)?;
            }
            let here = if length <= most {
                length
            } else {
                let here = least + (length - least) % (self.usable - 4);
                if here <= most { here } else { least }
            };
            let end = self.usable - rest.len() + here;
            places.push((start, if here < length { end + 4 } else { end }));
            cells.push(Cell {
                before,
                length,
                start: rest.get(..here)?,
                rest: if here < length {
                    Some(number(rest, here)?)
                } else {
                    None
                },
            });
        }
        places.sort_unstable();
        let apart = places.windows(2).all(|next| next[0].1 <= next[1].0);
        apart.then_some((cells, after))
    }
    /// The first `length` bytes of a row, or a few more, and none past the
    /// `most` it may hold. No row has more than it says itself, and its pages
    /// could go round for good.
    fn whole(&self, cell: &Cell, length: usize, most: usize) -> Option<Vec<u8>> {
        if length > most.min(cell.length) {
            return None;
        }
        let mut row = cell.start.to_vec();
        let mut next = cell.rest;
        while row.len() < length {
            let page = self.page(next?)?;
            let part = (cell.length - row.len()).min(self.usable - 4);
            row.extend_from_slice(page.get(4..4 + part)?);
            next = Some(number(&page, 0)?);
        }
        Some(row)
    }
    /// The key of a row, its first value.
    fn key(&self, cell: &Cell) -> Option<Vec<u8>> {
        let (from, length, _) = columns(cell.start)?;
        let row = self.whole(cell, from.checked_add(length)?, NAME)?;
        Some(row.get(from..from + length)?.to_vec())
    }
    /// The value of the row with this key, in the table that starts here.
    fn find(&self, table: u32, key: &[u8]) -> Option<Vec<u8>> {
        let mut at = table;
        for _ in 0..DEPTH {
            let page = self.page(at)?;
            let (cells, mut next) = self.cells(&page, 0, 10)?;
            for cell in &cells {
                let name = self.key(cell)?;
                if key == name {
                    let row = self.whole(cell, cell.length, ROW)?;
                    let (from, length, value) = columns(&row)?;
                    let from = from + length;
                    return Some(row.get(from..from.checked_add(value)?)?.to_vec());
                }
                if key < name.as_slice() {
                    next = cell.before;
                    break;
                }
            }
            at = next?;
        }
        None
    }
    /// Every key of the table that starts here, if there's `room` for all.
    fn keys(&self, table: u32, mut room: usize) -> Option<Vec<Vec<u8>>> {
        let mut keys = vec![];
        let (mut seen, mut ahead) = (BTreeSet::new(), vec![table]);
        while let Some(at) = ahead.pop() {
            // A page that leads back to itself isn't part of a table.
            if !seen.insert(at) {
                return None;
            }
            let page = self.page(at)?;
            let (cells, after) = self.cells(&page, 0, 10)?;
            for cell in &cells {
                let key = self.key(cell)?;
                room = room.checked_sub(size_of::<Vec<u8>>() + key.len())?;
                keys.push(key);
                ahead.extend(cell.before);
            }
            ahead.extend(after);
        }
        Some(keys)
    }
}
/// Four bytes as SQLite writes a number.
fn number(bytes: &[u8], at: usize) -> Option<u32> {
    let four = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(four.try_into().ok()?))
}
/// A number that takes as many bytes as it needs, up to nine.
fn varint(rest: &mut &[u8]) -> Option<u64> {
    let mut n = 0;
    for i in 0..9 {
        let (byte, after) = rest.split_first()?;
        *rest = after;
        if i == 8 {
            return Some(n << 8 | u64::from(*byte));
        }
        n = n << 7 | u64::from(byte & 0x7f);
        if *byte < 0x80 {
            break;
        }
    }
    Some(n)
}
/// How long a value is, going by the number SQLite gives its type.
fn width(kind: u64) -> Option<usize> {
    match kind {
        0 | 8 | 9 => Some(0),
        1..=4 => Some(kind as usize),
        5 => Some(6),
        6 | 7 => Some(8),
        10 | 11 => None,
        _ => usize::try_from((kind - 12) / 2).ok(),
    }
}
/// Where the first value of a row starts, how long it is, and how long the
/// second one is.
fn columns(row: &[u8]) -> Option<(usize, usize, usize)> {
    let mut rest = row;
    let head = usize::try_from(varint(&mut rest)?).ok()?;
    let key = width(varint(&mut rest)?)?;
    let value = width(varint(&mut rest)?)?;
    // A row of these tables holds two values and nothing else.
    (head == row.len() - rest.len()).then_some((head, key, value))
}
/// Every value of a row.
fn values(row: &[u8]) -> Option<Vec<&[u8]>> {
    let mut rest = row;
    let head = usize::try_from(varint(&mut rest)?).ok()?;
    let mut kinds = row.get(row.len() - rest.len()..head)?;
    let mut from = head;
    let mut found = vec![];
    while !kinds.is_empty() {
        let length = width(varint(&mut kinds)?)?;
        found.push(row.get(from..from.checked_add(length)?)?);
        from += length;
    }
    Some(found)
}
/// Where the newest copy of each page is in the file that SQLite writes ahead
/// of the database. Only writes that were finished count, and each one that is
/// still good proves it with a sum over all before it.
fn newer(log: &[u8], size: usize) -> BTreeMap<u32, usize> {
    let mut found = BTreeMap::new();
    let little = match number(log, 0) {
        Some(0x377f_0682) => true,
        Some(0x377f_0683) => false,
        _ => return found,
    };
    let sum = |(mut a, mut b): (u32, u32), bytes: &[u8]| {
        for pair in bytes.as_chunks::<8>().0 {
            let [w, x, y, z, rest @ ..] = *pair;
            let read = |four| match little {
                true => u32::from_le_bytes(four),
                false => u32::from_be_bytes(four),
            };
            a = a.wrapping_add(read([w, x, y, z])).wrapping_add(b);
            b = b.wrapping_add(read(rest)).wrapping_add(a);
        }
        (a, b)
    };
    let pair = |at: usize| Some((number(log, at)?, number(log, at + 4)?));
    let Some(mut sums) = log.get(..24).map(|head| sum((0, 0), head)) else {
        return found;
    };
    if pair(24) != Some(sums) || number(log, 8) != u32::try_from(size).ok() {
        return found;
    }
    let mut unfinished = vec![];
    let mut at = 32;
    while let Some(frame) = log.get(at..at + 24 + size) {
        sums = sum(sum(sums, &frame[..8]), &frame[24..]);
        // The two numbers in the file's head change each time SQLite starts it
        // over, so what an earlier round left doesn't match.
        if pair(at + 8) != pair(16) || pair(at + 16) != Some(sums) {
            break;
        }
        let page = number(frame, 0).unwrap_or(0);
        unfinished.push((page, at + 24));
        if number(frame, 4) != Some(0) {
            found.extend(unfinished.drain(..));
        }
        at += 24 + size;
    }
    found
}

/// Reads a row as pnpm packs it: MessagePack, where the names of an object's
/// fields are written once and later objects of that shape refer to them.
struct Unpack<'a> {
    rest: &'a [u8],
    shapes: BTreeMap<u8, Vec<String>>,
    /// How much more memory it may take.
    room: usize,
}
impl<'a> Unpack<'a> {
    /// The value that a row holds. It takes its memory from `room`.
    fn all(row: &'a [u8], room: &mut usize) -> Option<Value> {
        let mut unpack = Self {
            rest: row,
            shapes: BTreeMap::new(),
            room: *room,
        };
        let value = unpack.value(NESTED);
        *room = unpack.room;
        value.filter(|_| unpack.rest.is_empty())
    }
    fn spend(&mut self, memory: usize) -> Option<()> {
        self.room = self.room.checked_sub(memory)?;
        Some(())
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (part, rest) = self.rest.split_at_checked(n)?;
        self.rest = rest;
        Some(part)
    }
    fn number(&mut self, n: usize) -> Option<u64> {
        let bytes = self.take(n)?;
        Some(bytes.iter().fold(0, |n, b| n << 8 | u64::from(*b)))
    }
    fn length(&mut self, n: usize) -> Option<usize> {
        usize::try_from(self.number(n)?).ok()
    }
    fn text(&mut self, n: usize) -> Option<String> {
        self.spend(n)?;
        String::from_utf8(self.take(n)?.into()).ok()
    }
    fn list(&mut self, n: usize, deeper: usize) -> Option<Value> {
        (0..n).map(|_| self.value(deeper)).collect()
    }
    fn map(&mut self, n: usize, deeper: usize) -> Option<Value> {
        self.spend(OBJECT)?;
        let mut map = Map::new();
        for _ in 0..n {
            let Value::String(name) = self.value(deeper)? else {
                return None;
            };
            map.insert(name, self.value(deeper)?);
        }
        Some(map.into())
    }
    fn shaped(&mut self, shape: u8, deeper: usize) -> Option<Value> {
        let names = self.shapes.get(&shape)?;
        let memory = |name: &String| size_of::<String>() + name.len();
        self.spend(OBJECT + names.iter().map(memory).sum::<usize>())?;
        let names = self.shapes.get(&shape)?.clone();
        let mut map = Map::new();
        for name in names {
            map.insert(name, self.value(deeper)?);
        }
        Some(map.into())
    }
    fn value(&mut self, depth: usize) -> Option<Value> {
        let deeper = depth.checked_sub(1)?;
        self.spend(size_of::<Value>())?;
        let head = self.take(1)?[0];
        Some(match head {
            // The number of a shape, once it has one, and a plain number
            // until then.
            0x40..=0x7f if self.shapes.contains_key(&head) => self.shaped(head, deeper)?,
            0..=0x7f => head.into(),
            0x80..=0x8f => self.map((head & 15).into(), deeper)?,
            0x90..=0x9f => self.list((head & 15).into(), deeper)?,
            0xa0..=0xbf => self.text((head & 31).into())?.into(),
            0xc0 => Value::Null,
            0xc2 | 0xc3 => (head == 0xc3).into(),
            0xca => f32::from_bits(self.number(4)? as u32).into(),
            0xcb => f64::from_bits(self.number(8)?).into(),
            0xcc..=0xcf => self.number(1 << (head - 0xcc))?.into(),
            0xd0 => (self.number(1)? as i8).into(),
            0xd1 => (self.number(2)? as i16).into(),
            0xd2 => (self.number(4)? as i32).into(),
            0xd3 => (self.number(8)? as i64).into(),
            0xd4 => match self.take(2)? {
                // A new shape, with its first object.
                [b'r', shape @ 0x40..=0x7f] => {
                    let name = |v: &Value| v.as_str().map(str::to_owned);
                    let names = self.value(deeper)?;
                    let names: Option<_> = names.as_array()?.iter().map(name).collect();
                    self.shapes.insert(*shape, names?);
                    self.shaped(*shape, deeper)?
                }
                [0, 0] => Value::Null,
                _ => return None,
            },
            0xd9..=0xdb => {
                let n = self.length(1 << (head - 0xd9))?;
                self.text(n)?.into()
            }
            0xdc | 0xdd => {
                let n = self.length(2 << (head - 0xdc))?;
                self.list(n, deeper)?
            }
            0xde | 0xdf => {
                let n = self.length(2 << (head - 0xde))?;
                self.map(n, deeper)?
            }
            0xe0..=0xff => (head as i8).into(),
            _ => return None,
        })
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    /// A store in a disposable folder, with an open connection to its index,
    /// as a pnpm that is still running has. Closing it would tidy up.
    struct Store {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
        db: Connection,
    }
    impl Store {
        fn new(page: u32) -> Self {
            let tmp = crate::disposable::folder().unwrap();
            let dir = tmp.path().canonicalize().unwrap();
            let db = Connection::open(dir.join("index.db")).unwrap();
            db.execute_batch(&format!(
                "PRAGMA page_size={page}; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE package_index (key TEXT PRIMARY KEY, data BLOB NOT NULL) WITHOUT ROWID;
                 CREATE TABLE package_index_alias (key TEXT PRIMARY KEY, target TEXT NOT NULL) WITHOUT ROWID;"
            ))
            .unwrap();
            Self { _tmp: tmp, dir, db }
        }
        fn put(&self, key: &str, data: &[u8]) {
            let add = "INSERT OR REPLACE INTO package_index VALUES (?1, ?2)";
            self.db.execute(add, (key, data)).unwrap();
        }
        fn run(&self, sql: &str) {
            self.db.execute_batch(sql).unwrap();
        }
        /// Every row, as SQLite reads them.
        fn rows(&self) -> BTreeMap<Vec<u8>, Vec<u8>> {
            rows(&self.db)
        }
        /// Every row, as this module reads them.
        fn read(&self) -> BTreeMap<Vec<u8>, Vec<u8>> {
            read(&self.dir)
        }
    }
    fn rows(db: &Connection) -> BTreeMap<Vec<u8>, Vec<u8>> {
        let mut all = db.prepare("SELECT key, data FROM package_index").unwrap();
        let row = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?.into_bytes(), r.get(1)?));
        let found = all.query_map((), row).unwrap();
        found.map(Result::unwrap).collect()
    }
    fn read(store: &Path) -> BTreeMap<Vec<u8>, Vec<u8>> {
        let index = Index::open(store).unwrap();
        let keys = index.pages.keys(index.rows, NAMES).unwrap().into_iter();
        keys.map(|key| {
            let row = index.pages.find(index.rows, &key).unwrap();
            (key, row)
        })
        .collect()
    }
    /// A list of files as pnpm packs it. The second file refers to the shape
    /// that the first one defines.
    fn row(size: u8) -> Vec<u8> {
        let mut row = b"\xd4r\x40\x92\xa4algo\xa5files\xa6sha512\x82".to_vec();
        row.extend(b"\xa8index.js\xd4r\x41\x92\xa6digest\xa4size\xa2ab");
        row.push(size);
        row.extend(b"\xa9README.md\x41\xa2cd\xcd\x01\x00");
        row
    }

    #[test]
    fn reads_every_row_that_sqlite_does() {
        for page in [512, 4096, 65536] {
            let store = Store::new(page);
            store.run("BEGIN");
            for n in 0..600_usize {
                // From rows that fit on a page to some that take many.
                let data = vec![n as u8; n * n % 9000];
                store.put(&format!("sha512-{}\tpackage-{n}@1.0.0", n * 7919), &data);
            }
            store.run("COMMIT");
            // All of it is still in the file beside the database.
            assert_eq!(store.rows().len(), 600);
            assert_eq!(store.read(), store.rows(), "{page}");
            // Some of it is in both, and some in only one of them.
            store.run("PRAGMA wal_checkpoint(PASSIVE)");
            store.run("DELETE FROM package_index WHERE key LIKE '%5@1.0.0'");
            store.put("sha512-1\tlong@1.0.0", &vec![1; 200_000]);
            assert_eq!(store.read(), store.rows(), "{page}");
            // The next round starts the file over and leaves the end of the
            // last one behind.
            store.run("PRAGMA wal_checkpoint(RESTART)");
            store.put("sha512-2\tshort@1.0.0", b"short");
            assert_eq!(store.read(), store.rows(), "{page}");
            store.run("PRAGMA wal_checkpoint(TRUNCATE)");
            assert_eq!(store.read(), store.rows(), "{page}");
            let index = Index::open(&store.dir).unwrap();
            for missing in ["", "a", "sha512-2\tshort@1.0.1", "zzz"] {
                assert!(index.pages.find(index.rows, missing.as_bytes()).is_none());
            }
        }
    }
    #[test]
    fn a_write_that_did_not_finish_does_not_count() {
        let store = Store::new(4096);
        store.put("sha512-1\ta@1.0.0", b"before");
        let before = store.rows();
        // Too much for memory, so SQLite writes it out before it is done.
        store.run("PRAGMA cache_size=1; BEGIN");
        for n in 0..200 {
            store.put(&format!("sha512-{n}\tb@1.0.0"), &[7; 5000]);
        }
        let log = store.dir.join("index.db-wal");
        assert!(log.metadata().unwrap().len() > 500_000);
        assert_eq!(store.read(), before);
        store.run("COMMIT");
        assert_eq!(store.read(), store.rows());
        // Neither does one that is damaged, nor anything after it.
        let mut bytes = fs::read(&log).unwrap();
        bytes[32 + 24 + 100] ^= 1;
        fs::write(&log, bytes).unwrap();
        assert!(Index::open(&store.dir).is_none_or(|index| {
            let row = index.pages.find(index.rows, b"sha512-7\tb@1.0.0");
            row.is_none()
        }));
    }
    #[test]
    fn a_damaged_index_gives_no_answer() {
        let store = Store::new(512);
        for n in 0..60_u8 {
            store.put(&format!("sha512-{n}\tp{n}@1.0.0"), &row(n));
        }
        store.run("PRAGMA wal_checkpoint(TRUNCATE)");
        let file = store.dir.join("index.db");
        let good = fs::read(&file).unwrap();
        // Every byte in turn. Nothing may panic, hang or take all memory.
        for at in (0..good.len()).step_by(3) {
            let mut bytes = good.clone();
            bytes[at] = !bytes[at];
            fs::write(&file, bytes).unwrap();
            if let Some(index) = Index::open(&store.dir) {
                index.listed("sha512-41", "p41@1.0.0");
                index.earlier("p7@1.0.0");
            }
        }
        for end in [0, 50, 100, 512, 700, good.len() - 600] {
            fs::write(&file, &good[..end]).unwrap();
            if let Some(index) = Index::open(&store.dir) {
                assert!(index.earlier("p7@1.0.0").is_none(), "{end}");
            }
        }
        fs::remove_file(&file).unwrap();
        assert!(Index::open(&store.dir).is_none());
    }
    /// The row of a package with many files goes on over pages of its own,
    /// each of which names the next.
    #[test]
    fn a_damaged_row_on_pages_of_its_own_gives_no_answer() {
        const PAGE: usize = 512;
        let store = Store::new(PAGE as u32);
        for n in 0..4_u8 {
            // One file with a name of 1280 letters.
            let mut row = b"\x81\xa5files\x81\xda\x05\x00".to_vec();
            row.extend([b'a' + n; 1280]);
            row.extend(b"\x82\xa6digest\xa2ab\xa4size\x05");
            store.put(&format!("sha512-{n}\tp{n}@1.0.0"), &row);
        }
        store.run("PRAGMA wal_checkpoint(TRUNCATE)");
        let file = store.dir.join("index.db");
        let good = fs::read(&file).unwrap();
        let found = Index::open(&store.dir)
            .unwrap()
            .listed("sha512-3", "p3@1.0.0");
        assert!(found.unwrap().hashes(&"d".repeat(1280)).eq(["ab"]));
        // The same again with the last page of each row leading to itself.
        let mut round = good.clone();
        let mut ends = 0;
        for (n, page) in round.chunks_mut(PAGE).enumerate().skip(1) {
            if page[..4] == [0; 4] {
                page[..4].copy_from_slice(&(n as u32 + 1).to_be_bytes());
                ends += 1;
            }
        }
        assert!(ends >= 4, "{ends}");
        // Nothing may panic, hang or take all memory.
        for base in [good, round] {
            for at in (100..base.len()).step_by(3) {
                let mut bytes = base.clone();
                bytes[at] = !bytes[at];
                fs::write(&file, bytes).unwrap();
                if let Some(index) = Index::open(&store.dir) {
                    index.listed("sha512-3", "p3@1.0.0");
                    index.earlier("p3@1.0.0");
                }
            }
        }
    }
    /// The name of a real row takes two bytes to say how long it is, so one that
    /// is damaged can ask for more than the whole row has.
    #[test]
    fn a_name_that_is_longer_than_its_row_gives_no_answer() {
        const PAGE: usize = 512;
        let store = Store::new(PAGE as u32);
        let sum = format!("sha512-{}", "a".repeat(88));
        let mut row = b"\x81\xa5files\x81\xda\x05\x00".to_vec();
        row.extend([b'd'; 1280]);
        row.extend(b"\x82\xa6digest\xa2ab\xa4size\x05");
        store.put(&format!("{sum}\tp@1.0.0"), &row);
        store.run("PRAGMA wal_checkpoint(TRUNCATE)");
        assert!(
            Index::open(&store.dir)
                .unwrap()
                .listed(&sum, "p@1.0.0")
                .is_some()
        );

        let file = store.dir.join("index.db");
        let mut bytes = fs::read(&file).unwrap();
        // The last page of the row leads to itself.
        let last = (1..bytes.len() / PAGE).rfind(|n| bytes[n * PAGE..][..4] == [0; 4]);
        let last = last.unwrap();
        bytes[last * PAGE..][..4].copy_from_slice(&(last as u32 + 1).to_be_bytes());
        // Its page has only the beginning of the row.
        let name = bytes.windows(7).position(|part| part == b"sha512-");
        // Two bytes about the name, then two about the list of files.
        let long = &mut bytes[name.unwrap() - 4];
        assert_eq!(*long, 0x81);
        *long = 0xbf;
        fs::write(&file, bytes).unwrap();
        let index = Index::open(&store.dir).unwrap();
        assert!(index.listed(&sum, "p@1.0.0").is_none());
        assert!(index.earlier("p@1.0.0").is_none());
    }
    /// Many places on a page can lead to one long name, so a small file can stand
    /// for more names than fit in memory.
    #[test]
    fn names_that_take_all_memory_give_no_answer() {
        const PAGE: usize = 4096;
        let good = |name: &str| {
            let store = Store::new(PAGE as u32);
            store.put(&format!("sha512-1\t{name}"), &row(5));
            store.run("PRAGMA wal_checkpoint(TRUNCATE)");
            let index = Index::open(&store.dir).unwrap();
            let fits = name.len() < NAME;
            assert_eq!(index.earlier(name).is_some(), fits);
            assert_eq!(index.listed("sha512-1", name).is_some(), fits);
            (store, index)
        };
        good(&"n".repeat(2 * 1024 * 1024));
        for name in ["n".repeat(200), "n".repeat(60_000)] {
            let (store, index) = good(&name);
            // The page has one row. Now it says that it has it many times.
            let file = store.dir.join("index.db");
            let good = fs::read(&file).unwrap();
            for times in [2, 1500] {
                let mut bytes = good.clone();
                let page = &mut bytes[(index.rows as usize - 1) * PAGE..][..PAGE];
                assert_eq!(page[3..5], [0, 1]);
                page[3..5].copy_from_slice(&(times as u16).to_be_bytes());
                for i in 1..times {
                    page.copy_within(8..10, 8 + 2 * i);
                }
                fs::write(&file, bytes).unwrap();
                let index = Index::open(&store.dir).unwrap();
                assert!(index.earlier(&name).is_none(), "{times}");
                assert!(index.listed("sha512-1", &name).is_none(), "{times}");
            }
        }
        // The names of many rows are limited together.
        let store = Store::new(PAGE as u32);
        for n in 0..100 {
            store.put(&format!("sha512-{n}\tp@1.0.0"), &row(5));
        }
        let index = Index::open(&store.dir).unwrap();
        let keys = |room| index.pages.keys(index.rows, room).map(|keys| keys.len());
        assert_eq!(keys(100 * 50), Some(100));
        assert_eq!(keys(100 * 30), None);
        // So are the lists of many packages.
        let list = |n: usize| index.listed(&format!("sha512-{n}"), "p@1.0.0").is_some();
        assert!((0..100).all(list));
        index.room.set(5000);
        assert!(list(0) && !(0..10).all(list) && index.earlier("p@1.0.0").is_none());
    }
    /// A small row can stand for more than fits in memory, because each object of
    /// a known shape takes one byte and has all of its names.
    #[test]
    fn a_row_that_takes_all_memory_gives_no_answer() {
        let list = |names: &[u8], n: u32, values: &[u8]| {
            let mut row = b"\x81\xa5files\xdf".to_vec();
            row.extend(n.to_be_bytes());
            for i in 0..n {
                row.push(0xaa);
                row.extend(format!("{i:010}").bytes());
                match i {
                    0 => row.extend([b"\xd4r\x40", names].concat()),
                    _ => row.push(0x40),
                }
                row.extend(values);
            }
            Listing::read(&row, &mut { ROOM }).map(|found| found.files.len())
        };
        // As pnpm writes them, for more files than any package has.
        let names = b"\x94\xa9checkedAt\xa6digest\xa4mode\xa4size";
        let mut values = b"\xcb\x42\x79\0\0\0\0\0\0\xd9\x80".to_vec();
        values.extend([b'0'; 128]);
        values.extend(b"\xcd\x01\xa4\x05");
        assert_eq!(list(names, 100_000, &values), Some(100_000));
        // These would take 400 MB.
        let mut names = b"\x92\xa4size\xda\x10\x00".to_vec();
        names.extend([b'x'; 4096]);
        assert_eq!(list(&names, 100, b"\x05\x01"), Some(100));
        assert_eq!(list(&names, 100_000, b"\x05\x01"), None);
        // The lists of all downloads of a package share that memory.
        let mut room = 5000;
        let mut read = || Listing::read(&row(5), &mut room).is_some();
        assert!(read());
        assert!((0..9).any(|_| !read()));
    }
    #[test]
    fn finds_a_package_by_its_download_or_by_its_name() {
        let store = Store::new(4096);
        store.put("sha512-A\tvue@3.5.22", &row(5));
        store.put("sha512-B\tvue@3.5.22", &row(6));
        store.run(
            "INSERT INTO package_index_alias VALUES
             ('sha512-C' || char(9) || 'vue@3.5.22', 'sha512-B' || char(9) || 'vue@3.5.22')",
        );
        let before = |name: &str| store.dir.join(name).metadata().unwrap().modified().unwrap();
        let files = ["index.db", "index.db-wal", "index.db-shm"];
        let times = files.map(before);
        let index = Index::open(&store.dir).unwrap();
        let sizes = |found: Option<Listing>| {
            let found = found.unwrap();
            let holds = |path: &str, size| !found.holds(path, size, |_| false).is_empty();
            assert!(holds("README.md", 256) && !holds("readme.md", 256));
            let other = found.holds("readme.md", 256, |name| name == "README.md");
            assert!(other.len() == 1 && other[0].hash == "cd");
            assert!(!holds("README.md", 5) && !holds("notes.txt", 5));
            assert!(!found.recorded && !found.unrecorded);
            assert!(found.hashes("README.md").eq(["cd"]) && found.hashes("x").next().is_none());
            [5, 6].map(|size| holds("index.js", size))
        };
        assert_eq!(sizes(index.listed("sha512-A", "vue@3.5.22")), [true, false]);
        assert_eq!(sizes(index.listed("sha512-C", "vue@3.5.22")), [false, true]);
        assert!(index.listed("sha512-A", "vue@3.5.21").is_none());
        // Nothing says which of the two an earlier install used.
        assert_eq!(sizes(index.earlier("vue@3.5.22")), [true, true]);
        assert!(index.earlier("vue@3.5.21").is_none());
        // Reading left the store as it was.
        assert_eq!(files.map(before), times);
        assert_eq!(fs::read_dir(&store.dir).unwrap().count(), 3);
    }
    /// The indexes that the published pnpm left, in the image that the checks
    /// run in.
    #[test]
    fn reads_the_index_that_pnpm_writes() {
        let Some(real) = std::env::var_os("BOTMOP_REAL_OUTPUT").map(PathBuf::from) else {
            eprintln!("skipped: no sample installs here");
            return;
        };
        for project in [
            "pnpm/node_modules",
            "pnpm-earlier/node_modules",
            "shared/app",
        ] {
            let from = real.join(project).join(".pnpm-store/v11");
            let tmp = crate::disposable::folder().unwrap();
            let store = tmp.path().canonicalize().unwrap();
            for name in ["index.db", "index.db-wal"] {
                if from.join(name).exists() {
                    fs::copy(from.join(name), store.join(name)).unwrap();
                }
            }
            let found = read(&store);
            assert!(
                found
                    .values()
                    .all(|row| Listing::read(row, &mut { ROOM }).is_some())
            );
            let index = Index::open(&store).unwrap();
            let vue = index.earlier("vue@3.5.22").unwrap();
            assert!(vue.files.contains_key("dist/vue.cjs.js"), "{project}");
            assert!(!vue.unrecorded, "{project}");
            // SQLite may tidy up as it reads, so it comes last.
            let db = Connection::open(store.join("index.db")).unwrap();
            assert_eq!(found, rows(&db), "{project}");
            assert!(found.len() > 20, "{project}");
        }
    }
    #[test]
    fn a_package_that_changes_itself_is_only_checked_against_a_record_of_it() {
        // MessagePack without shapes, which pnpm reads as well.
        let files = b"\xa5files\x81\xa5bin/x\x81\xa4size\x05";
        let list = |fields: u8, more: &[u8]| {
            let row = [&[0x80 | fields], files.as_slice(), more].concat();
            Listing::read(&row, &mut { ROOM }).unwrap()
        };
        let plain = list(1, b"");
        assert!(!plain.unrecorded && !plain.recorded);
        assert!(list(2, b"\xadrequiresBuild\xc3").unrecorded);
        assert!(!list(2, b"\xadrequiresBuild\xc2").unrecorded);
        let scripts = b"\xa8manifest\x81\xa7scripts\x81\xabpostinstall\xa1x";
        assert!(list(2, scripts).unrecorded);
        let effects = b"\xadrequiresBuild\xc3\xabsideEffects\x81\xa5linux\x81\xa5added\x81\xa5bin/x\x81\xa4size\x07";
        let built = list(3, effects);
        assert!(built.recorded && !built.unrecorded);
        let holds = |size| !built.holds("bin/x", size, |_| false).is_empty();
        assert!(holds(5) && !holds(6) && holds(7));
        // Some tools write a whole number like one with a fraction. A size that
        // really has one is damaged.
        let size = |bytes: &[u8]| {
            let row = [b"\x81\xa5files\x81\xa1x\x81\xa4size\xcb".as_slice(), bytes].concat();
            Listing::read(&row, &mut { ROOM })
                .map(|found| !found.holds("x", 3, |_| false).is_empty())
        };
        assert_eq!(size(&3_f64.to_be_bytes()), Some(true));
        for wrong in [3.7, -3.0, f64::NAN, f64::INFINITY] {
            assert_eq!(size(&wrong.to_be_bytes()), None);
        }
        // Not a list of files at all.
        for row in [
            b"".as_slice(),
            b"\xc0",
            b"\x80",
            b"\x81\xa5files\xc0",
            b"\xc1",
        ] {
            assert!(Listing::read(row, &mut { ROOM }).is_none());
        }
    }

    #[test]
    fn a_checksum_reads_as_the_hash_that_pnpm_names_files_by() {
        // Of nothing at all.
        let empty = "sha512-z4PhNX7vuL3xVChQ1m2AB9Yg5AULVxXcg/SpIdNs6c5H0NE8XYXysP+DGNKHfuwvY7kxvUdBeoGlODJ6+SfaPg==";
        let hash = "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
                    47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e";
        assert_eq!(hexadecimal(empty).as_deref(), Some(hash));
        for other in [
            "",
            "sha512-",
            "sha512-AAAA==",
            "sha1-2jmj7l5rSw0yVb/vlWAYkK/YBwk=",
            &empty.replace('z', "_"),
            &empty[..empty.len() - 2],
        ] {
            assert_eq!(hexadecimal(other), None, "{other}");
        }
    }

    /// pnpm 10 has a file for each package.
    #[test]
    fn the_lists_of_pnpm_10_say_what_later_ones_do() {
        let tmp = crate::disposable::folder().unwrap();
        let store = tmp.path().canonicalize().unwrap().join("v10");
        let sum = |c: char| format!("sha512-{}==", c.to_string().repeat(86));
        let hash = |c: char| hexadecimal(&sum(c)).unwrap();
        let add = |download: char, name: &str, row: &str| {
            let hash = hash(download);
            let folder = store.join("index").join(&hash[..2]);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join(format!("{}-{name}.json", &hash[2..64])), row).unwrap();
        };
        let file = |c: char, size: u64| {
            let sum = sum(c);
            format!(r#"{{"checkedAt":1700000000000,"integrity":"{sum}","mode":420,"size":{size}}}"#)
        };
        let row = |more: &str| {
            let (index, about) = (file('A', 3), file('Q', 4));
            format!(r#"{{"name":"x","files":{{"index.js":{index},"old.js":{about}}}{more}}}"#)
        };
        assert!(super::Store::open(&store).is_none());
        add('g', "@a+b@1.0.0", &row(""));
        let patched = format!(
            r#","sideEffects":{{"linux;x64;node24;patch=01ab":{{"added":{{"index.js":{}}},"deleted":["old.js"]}}}}"#,
            file('w', 5)
        );
        add('w', "c@2.0.0", &row(&patched));
        add('A', "d@3.0.0", "not a list");
        let lists = super::Store::open(&store).unwrap();
        let same = |_: &str| false;
        let one = lists.listed(&sum('g'), "@a/b@1.0.0").unwrap();
        let known = Contents {
            size: 3,
            hash: hash('A'),
            checked: Some(1_700_000_000_000),
        };
        assert_eq!(one.holds("index.js", 3, same), [known]);
        assert!(one.holds("index.js", 5, same).is_empty());
        assert!(one.holds("mine.js", 3, same).is_empty());
        assert!(!one.recorded && !one.unrecorded);
        // Another download of that version isn't this one.
        assert!(lists.listed(&sum('w'), "@a/b@1.0.0").is_none());
        assert!(lists.listed("sha1-AAAA", "@a/b@1.0.0").is_none());
        assert!(lists.listed(&sum('A'), "d@3.0.0").is_none());
        // Nothing says which download an earlier install had.
        assert!(lists.earlier("@a/b@1.0.0").is_some());
        assert!(lists.earlier("a@1.0.0").is_none() && lists.earlier("d@3.0.0").is_none());

        let two = lists.listed(&sum('w'), "c@2.0.0").unwrap();
        assert!(two.recorded);
        assert_eq!(two.holds("index.js", 5, same)[0].hash, hash('w'));
        let patches = |all: &[&str]| all.iter().map(|hash| hash.to_string()).collect();
        let versions = |all: &[&str]| lists.versions(&sum('w'), "c@2.0.0", &patches(all));
        let sizes = |all: &Whole| -> Vec<_> {
            let one = |(name, c): (&String, &Contents)| (name.clone(), c.size);
            all.iter().map(one).collect()
        };
        let (index, old) = ("index.js".to_string(), "old.js".to_string());
        let first = vec![(index.clone(), 3), (old, 4)];
        // Only a patch that the project has counts.
        for others in [&[][..], &["02cd"]] {
            let found = versions(others).unwrap();
            assert!(found.iter().map(sizes).eq(std::iter::once(first.clone())));
        }
        let found = versions(&["01ab", "02cd"]).unwrap();
        let found: Vec<_> = found.iter().map(sizes).collect();
        assert_eq!(found, [first, vec![(index, 5)]]);
    }
}
