//! The program that Electron downloads the first time someone starts it.
//!
//! npm is done by then, so the program is newer than npm's record, and on a Mac
//! it has links in it. Dates say nothing about it: the files of every download
//! from Electron have the same one, also those that people put in by hand.
//!
//! But Electron keeps the download in the home folder, and its package lists the
//! checksum of every download of its version. So Botmop can compare each file
//! with the one that Electron unpacked. It only reads that download, and never
//! gets one itself.
use super::{Entry, Result, json};
use crate::disk::{self, Identity, Time};
use anyhow::{Context, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// Where the package has the program.
const PROGRAM: &str = "dist";
/// What says which file in there to start, and which one that can be.
const START: &str = "path.txt";
const STARTS: [&str; 2] = ["Electron.app/Contents/MacOS/Electron", "electron"];
/// Why an install stays when there is no download to compare its Electron with.
pub(crate) const MISSING: &str = "electron_download";
/// The most a list of the files in a download may hold. One has 0.1 MB.
const LIST: u64 = 16 * 1024 * 1024;

/// What the program in an `electron` package is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Program {
    /// The one from Electron's own download, and nothing else.
    Own,
    /// Something in it isn't from there, or is missing.
    Changed,
    /// The download isn't there any more.
    Unknown,
}
/// The package whose program this file is part of, by its place in `node_modules`.
/// It can be inside another package, and Bun can keep each one in a folder of its
/// own. Finder leaves a file there when someone looks at the folder.
pub(super) fn part(rel: &Path) -> Option<&Path> {
    if !rel.iter().any(|part| part == "electron") || rel.ends_with(".DS_Store") {
        return None;
    }
    let package = |p: &&Path| *p == Path::new("electron") || p.ends_with("node_modules/electron");
    let holds = |p: &&Path| {
        let below = rel.strip_prefix(p);
        below.is_ok_and(|below| below == Path::new(START) || below.starts_with(PROGRAM))
    };
    rel.ancestors().filter(package).filter(holds).last()
}
/// The packages in this `node_modules` whose program is there, each with the files
/// of it. Electron has none until someone starts it.
pub(super) fn programs(found: &[Entry]) -> BTreeMap<&Path, Vec<&Entry>> {
    let mut all: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for e in found.iter().filter(|e| !e.directory) {
        if let Some(package) = part(&e.relative) {
            all.entry(package).or_default().push(e);
        }
    }
    all
}
/// What the program with these `files` is, in the package at `place` in this
/// `node_modules`. Without `reading`, this goes by the names and sizes of the
/// files. That is enough for the page that asks someone to confirm a removal, but
/// not for anything that decides whether an install may go. The download always
/// has to be the right one, because the copy has nothing without it.
pub(super) fn program(
    root: &Path,
    place: &Path,
    files: &[&Entry],
    reading: bool,
) -> Result<Program> {
    let cache = cache().unwrap_or_default();
    let package = root.join(place);
    let computer = computer(&package);
    let mut answer = Program::Unknown;
    for (path, sum) in downloads(&cache, &package)? {
        // One for another kind of computer says nothing about this program.
        let name = path.to_string_lossy().replace("-mas-", "-darwin-");
        if computer.is_some_and(|kind| !name.ends_with(kind)) {
            continue;
        }
        let Ok(mut zip) = disk::regular_file(&path) else {
            continue;
        };
        // Nor does one that can't be read through.
        if !matches(&zip, &sum).unwrap_or(false) {
            continue;
        }
        let Ok(list) = list(&mut zip) else {
            continue;
        };
        if same(&list, root, place, files, reading)? {
            return Ok(Program::Own);
        }
        answer = Program::Changed;
    }
    Ok(answer)
}
/// Make sure that the program of every `electron` package in this `node_modules`
/// is the one from its download, or say why the install stays.
pub(super) fn confirmed(root: &Path, found: &[Entry]) -> Result<()> {
    for (place, files) in programs(found) {
        match program(root, place, &files, true)? {
            Program::Own => {}
            Program::Changed => bail!(super::CHANGED),
            Program::Unknown => bail!(MISSING),
        }
    }
    Ok(())
}
/// The kind of computer that a program is for, as the name of its download ends.
/// None when nothing in it says so.
fn computer(package: &Path) -> Option<&'static str> {
    let mut head = [0; 20];
    let start = |name| disk::regular_file(&package.join(PROGRAM).join(name)).ok();
    let mut start = STARTS.into_iter().find_map(start)?;
    start.read_exact(&mut head).ok()?;
    match head {
        [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1, ..] => Some("-darwin-arm64.zip"),
        [0xcf, 0xfa, 0xed, 0xfe, 0x07, 0, 0, 1, ..] => Some("-darwin-x64.zip"),
        [0x7f, b'E', b'L', b'F', .., 62, 0] => Some("-linux-x64.zip"),
        [0x7f, b'E', b'L', b'F', .., 183, 0] => Some("-linux-arm64.zip"),
        [0x7f, b'E', b'L', b'F', .., 40, 0] => Some("-linux-armv7l.zip"),
        _ => None,
    }
}
/// Where Electron keeps its downloads.
fn cache() -> Option<PathBuf> {
    let set = |name| env::var_os(name).filter(|dir| !dir.is_empty());
    let own = || {
        let home = env::home_dir()?;
        let folder = match set("XDG_CACHE_HOME") {
            _ if cfg!(target_os = "macos") => home.join("Library/Caches"),
            Some(dir) => dir.into(),
            None => home.join(".cache"),
        };
        Some(folder.join("electron"))
    };
    let folder = set("electron_config_cache")
        .map(PathBuf::from)
        .or_else(own)?;
    folder.canonicalize().ok()
}
/// The downloads that can be the program of this package, each with the checksum
/// that the package has for it. There is one for every kind of computer, in a
/// folder named after the address it came from.
fn downloads(cache: &Path, package: &Path) -> Result<Vec<(PathBuf, String)>> {
    let Ok(sums) = json(&package.join("checksums.json")) else {
        // Early versions have no such list.
        return Ok(vec![]);
    };
    let about = json(&package.join("package.json"))?;
    let version = about["version"].as_str().context("installed_version")?;
    let begins = format!("electron-v{version}-");
    let mut all = vec![];
    for folder in fs::read_dir(cache).into_iter().flatten() {
        for file in fs::read_dir(folder?.path()).into_iter().flatten() {
            let file = file?;
            let name = file.file_name();
            let name = name.to_str().unwrap_or_default();
            let known = name.starts_with(&begins) && name.ends_with(".zip");
            if let Some(sum) = sums[name].as_str().filter(|_| known) {
                all.push((file.path(), sum.to_owned()));
            }
        }
    }
    Ok(all)
}
/// Whether a download is the one with this checksum. That takes a moment, so
/// each is read once for all the installs that have it.
fn matches(mut zip: &File, sum: &str) -> Result<bool> {
    type Read = (Identity, u64, Time, String);
    static READ: Mutex<Vec<Read>> = Mutex::new(vec![]);
    let m = zip.metadata()?;
    let (which, size, date) = (Identity::from(&m), m.len(), disk::written(&m));
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    let known = read
        .iter()
        .find(|(a, b, c, _)| (a, b, c) == (&which, &size, &date));
    if let Some((.., is)) = known {
        return Ok(is == sum);
    }
    let mut hash = Sha256::new();
    disk::read_through(zip.try_clone()?, &m, &mut |part| hash.update(part))?;
    zip.seek(SeekFrom::Start(0))?;
    let is = format!("{:x}", hash.finalize());
    let same = is == sum;
    read.push((which, size, date, is));
    Ok(same)
}
/// What a download says about one of its files.
#[derive(Debug, PartialEq)]
struct Listed {
    link: bool,
    size: u64,
    /// Of its contents, or of where the link points.
    sum: u32,
}
/// The files in a download, by where they go. A zip file has a list of them at its
/// end.
fn list(zip: &mut File) -> Result<BTreeMap<PathBuf, Listed>> {
    const LAST: u64 = 22;
    let end = zip.metadata()?.len();
    // Only a comment can come after the last record.
    let from = end.saturating_sub(LAST + u64::from(u16::MAX));
    let tail = piece(zip, from, end - from)?;
    let last = tail.windows(4).rposition(|at| at == b"PK\x05\x06");
    let last = last.and_then(|at| tail.get(at..at + LAST as usize));
    let last = last.context("not a zip file")?;
    let (count, size) = (short(last, 10), long(last, 12));
    ensure!(size <= LIST && size <= end, "unexpected zip file");
    let all = piece(zip, long(last, 16), size)?;
    let mut rest = &all[..];
    let mut files = BTreeMap::new();
    for _ in 0..count {
        const HEAD: usize = 46;
        ensure!(
            rest.len() >= HEAD && rest.starts_with(b"PK\x01\x02"),
            "unexpected zip file"
        );
        let name = HEAD + short(rest, 28);
        let next = name + short(rest, 30) + short(rest, 32);
        ensure!(rest.len() >= next, "unexpected zip file");
        let path = std::str::from_utf8(&rest[HEAD..name])?;
        if !path.ends_with('/') {
            // The upper half has the kind of file, as Unix writes it.
            let kind = (long(rest, 38) >> 16) & 0o170000;
            let file = Listed {
                link: kind == 0o120000,
                size: long(rest, 24),
                sum: long(rest, 16) as u32,
            };
            let twice = files.insert(PathBuf::from(path), file);
            ensure!(twice.is_none(), "unexpected zip file");
        }
        rest = &rest[next..];
    }
    ensure!(rest.is_empty(), "unexpected zip file");
    Ok(files)
}
fn piece(zip: &mut File, from: u64, size: u64) -> Result<Vec<u8>> {
    let mut piece = vec![];
    zip.seek(SeekFrom::Start(from))?;
    zip.take(size).read_to_end(&mut piece)?;
    ensure!(piece.len() as u64 == size, "unexpected zip file");
    Ok(piece)
}
fn short(from: &[u8], at: usize) -> usize {
    u16::from_le_bytes([from[at], from[at + 1]]).into()
}
fn long(from: &[u8], at: usize) -> u64 {
    u32::from_le_bytes([from[at], from[at + 1], from[at + 2], from[at + 3]]).into()
}
/// Whether the program has every file of a download and nothing else.
fn same(
    list: &BTreeMap<PathBuf, Listed>,
    root: &Path,
    place: &Path,
    files: &[&Entry],
    reading: bool,
) -> Result<bool> {
    // The package makes only one file itself, once it unpacked the rest.
    let (note, program) = (place.join(START), place.join(PROGRAM));
    let start = disk::read(&root.join(&note), 1024).unwrap_or_default();
    let start = Path::new(std::ffi::OsStr::from_bytes(&start));
    let known = STARTS.iter().any(|name| start == Path::new(name));
    if !known || !list.contains_key(start) || files.len() != list.len() + 1 {
        return Ok(false);
    }
    for e in files.iter().filter(|e| e.relative != note) {
        let listed = list.get(e.relative.strip_prefix(&program)?);
        let Some(listed) = listed.filter(|l| l.link == e.link.is_some() && l.size == e.size) else {
            return Ok(false);
        };
        let mut sum = crc32fast::Hasher::new();
        match &e.link {
            Some(to) => sum.update(to.as_os_str().as_bytes()),
            None => {
                // One that can't be opened can't be confirmed either.
                let file = disk::regular_file(&root.join(&e.relative))?;
                if !reading {
                    continue;
                }
                let m = file.metadata()?;
                if (m.len(), disk::written(&m)) != (e.size, e.mtime) {
                    return Ok(false);
                }
                disk::read_through(file, &m, &mut |part| sum.update(part))?;
            }
        }
        if sum.finalize() != listed.sum {
            return Ok(false);
        }
    }
    Ok(true)
}
