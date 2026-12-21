//! pnpm keeps each package once, in the workspace's `node_modules/.pnpm`, and
//! the `node_modules` of every project holds only links to them and the
//! commands they bring. `.modules.yaml` records the install, and a copy of
//! the lockfile it installed sits beside the packages.
//!
//! An install passes when every package in it is one that both lockfiles
//! list with the same download, every link leads to such a package or to a
//! project of the workspace, every command runs a file its package names,
//! and nothing was written after the install ended. Botmop reads pnpm's
//! files and never runs pnpm.
use super::{caches, hex, json, typescript};
use crate::{
    disk::{self, Entry, Manifest},
    git::Tree,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

/// A record that is missing parts, or that a pnpm Botmop doesn't know wrote.
const UNREADABLE: &str = "old_install_record";
/// The most a lockfile may hold. A large workspace's is a few megabytes.
const LOCKFILE: u64 = 64 * 1024 * 1024;

/// The pnpm install that a `node_modules` folder belongs to.
pub(super) struct Install {
    /// The project with the lockfile, whose `node_modules` holds the packages.
    workspace: PathBuf,
}
impl Install {
    /// The install a project's `node_modules` belongs to: its own, or the one
    /// of the workspace around it. npm's install is never one.
    pub(super) fn find(t: &Tree, pkg: &Path, root: &Path) -> Option<Self> {
        if !disk::vacant(&root.join(".package-lock.json")) {
            return None;
        }
        let recorded = |dir: &Path| {
            let record = dir.join("node_modules/.modules.yaml").symlink_metadata();
            record.is_ok_and(|m| m.is_file())
        };
        let mut above = pkg.ancestors().take_while(|p| p.starts_with(&t.path));
        let workspace = above.find(|p| recorded(p))?;
        Some(Self {
            workspace: workspace.into(),
        })
    }
    fn modules(&self) -> PathBuf {
        self.workspace.join("node_modules")
    }
    /// Whether an entry whose name means local data elsewhere is pnpm's or a
    /// package's own. A store kept inside the install has its index, and
    /// sorts files into folders by the first two characters of their hash,
    /// such as `db`. A package names its folders as it likes, such as
    /// `dist/db` for its database code. The check still reads every file in
    /// them.
    pub(super) fn keeps(&self, root: &Path, e: &Entry) -> bool {
        let named = |name: &str| e.directory && !name.starts_with('.');
        root == self.modules()
            && match parts(&e.relative)[..] {
                [
                    ".pnpm-store",
                    v,
                    "index.db" | "index.db-wal" | "index.db-shm",
                ] => numbered(v) && !e.directory,
                [".pnpm-store", v, "files", dir] => numbered(v) && e.directory && hex(dir, 2),
                [".pnpm-store", v, "links", .., name] => numbered(v) && named(name),
                [".pnpm", dir, "node_modules", .., name] => dir != "node_modules" && named(name),
                _ => false,
            }
    }
    pub(super) fn check(
        &self,
        t: &Tree,
        pkg: &Path,
        root: &Path,
        meta: &Value,
        m: &Manifest,
    ) -> Result<()> {
        let modules = self.modules();
        let lockfile = self.workspace.join("pnpm-lock.yaml");
        t.tracked(&lockfile)
            .ok()
            .context("missing_install_record")?;
        let own = pkg == self.workspace;
        if !own {
            let listed = t.tracked(&self.workspace.join("pnpm-workspace.yaml"));
            listed.ok().context("missing_install_record")?;
        }
        let record = json(&modules.join(".modules.yaml"))
            .ok()
            .context(UNREADABLE)?;
        let store = record["virtualStoreDir"].as_str().map(Path::new);
        ensure!(
            record["layoutVersion"] == 5
                && record["nodeLinker"] == "isolated"
                && store.is_some_and(|s| s == Path::new(".pnpm") || s == modules.join(".pnpm")),
            UNREADABLE
        );
        let mut packages = Packages {
            t,
            store: modules.join(".pnpm"),
            expected: Lockfile::read(&lockfile)?,
            installed: Lockfile::read(&modules.join(".pnpm/lock.yaml"))?,
            folders: BTreeMap::new(),
            projects: BTreeMap::new(),
        };
        // The project's own part of both lockfiles.
        let below = pkg.strip_prefix(&self.workspace)?;
        let importer = if own {
            "."
        } else {
            below.to_str().context(UNREADABLE)?
        };
        ensure!(
            packages.expected.importers.contains(importer)
                && packages.installed.importers.contains(importer),
            "lock_mismatch"
        );
        // pnpm writes its record and the copy of the lockfile as the install
        // ends. It writes nothing else after them.
        let end = written(&modules.join(".modules.yaml"))?;
        let end = end.max(written(&modules.join(".pnpm/lock.yaml"))?);
        let kept = own.then(|| kept_store(&record, &modules)).flatten();
        let caches = caches(t, pkg, root, meta, m)?;
        for e in m.entries.iter().skip(1) {
            if e.directory || caches.iter().any(|dir| e.relative.starts_with(dir)) {
                continue;
            }
            let place = root.join(&e.relative);
            if let Some(to) = &e.link {
                let to = land(place.parent().context("unsafe_entry")?, to);
                packages.folder(&to.context("unsafe_entry")?, true)?;
                continue;
            }
            if typescript(root, e) {
                continue;
            }
            // Whether the file belongs here, and if so whether pnpm wrote it
            // before the install ended.
            let known = match parts(&e.relative).as_slice() {
                [".bin", command] => Some(packages.command(&place, command)?),
                _ if !own => None,
                [".modules.yaml"] | [".pnpm", "lock.yaml"] => Some(true),
                // pnpm notes here each time it finds the install up to date,
                // as before it runs a script.
                [".pnpm-workspace-state-v1.json"] => {
                    let state = json(&place).ok().context(UNREADABLE)?;
                    ensure!(state["lastValidatedTimestamp"].is_number(), UNREADABLE);
                    Some(false)
                }
                [".pnpm", "node_modules", ".bin", command] => {
                    Some(packages.command(&place, command)?)
                }
                [".pnpm", dir, "node_modules", ..] if *dir != "node_modules" => {
                    let folder = packages.store.join(dir);
                    let package = packages.package(&folder)?;
                    Some(place.starts_with(&package)).filter(|inside| *inside)
                }
                [".pnpm-store", version, inside @ ..] if kept == Some(*version) => {
                    let store = modules.join(".pnpm-store").join(version);
                    Some(store_file(&mut packages, &store, inside)?)
                }
                _ => None,
            };
            let timed = known.context("unknown_package")?;
            // Many files share the install's last second, so a file from
            // that second is compared to the nanosecond.
            let later = e.mtime > end.0 || e.mtime == end.0 && written(&place)? > end;
            ensure!(!timed || !later, "later_writes");
        }
        Ok(())
    }
}

/// When a file was last written, to the nanosecond.
fn written(path: &Path) -> Result<(i64, i64)> {
    let m = path.symlink_metadata()?;
    Ok((m.mtime(), m.mtime_nsec()))
}
/// The store that pnpm keeps inside the install when it can't use the one in
/// the home folder, as for an agent that can't write there. The record names
/// it by its whole path, so a worktree that moved keeps it.
fn kept_store<'a>(record: &'a Value, modules: &Path) -> Option<&'a str> {
    let path = Path::new(record["storeDir"].as_str()?);
    let version = path.file_name()?.to_str()?;
    (numbered(version) && path == modules.join(".pnpm-store").join(version)).then_some(version)
}
/// A store's folder for one version of its layout, such as `v11`.
fn numbered(name: &str) -> bool {
    name.strip_prefix('v')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
/// A file of the store: one named by the hash of its contents, a package
/// that pnpm unpacked from them, or the index of both. Returns whether the
/// install's time applies to it.
fn store_file(packages: &mut Packages, store: &Path, inside: &[&str]) -> Result<bool> {
    let content = |name: &str| hex(name.strip_suffix("-exec").unwrap_or(name), 126);
    match inside {
        // The index is a database that pnpm updates as it closes.
        ["index.db" | "index.db-wal" | "index.db-shm"] => Ok(false),
        ["files", dir, name] if hex(dir, 2) && content(name) => Ok(true),
        ["links", scope, name, version, hash, "node_modules", ..] if hex(hash, 64) => {
            let full = match *scope {
                "@" => name.to_string(),
                _ if scope.starts_with('@') && scope.len() > 1 => format!("{scope}/{name}"),
                _ => anyhow::bail!("unknown_package"),
            };
            let folder = [*scope, *name, *version, *hash, "node_modules"];
            let folder = folder
                .iter()
                .fold(store.join("links"), |p, part| p.join(part));
            let package = folder.join(&full);
            ensure!(
                inside[6..].iter().collect::<PathBuf>().starts_with(&full),
                "unknown_package"
            );
            packages.unpacked(&package, &full, version)?;
            Ok(true)
        }
        _ => anyhow::bail!("unknown_package"),
    }
}

fn parts(rel: &Path) -> Vec<&str> {
    rel.iter().filter_map(|s| s.to_str()).collect()
}

/// Where a relative link in `dir` points, worked out without following
/// anything. A link that names a whole path has no answer.
fn land(dir: &Path, to: &Path) -> Option<PathBuf> {
    let mut path = dir.to_owned();
    for part in to.components() {
        match part {
            Component::Normal(name) => path.push(name),
            Component::ParentDir if path.pop() => {}
            Component::CurDir => {}
            _ => return None,
        }
    }
    disk::valid_path(&path).then_some(path)
}

/// The name of the package that a folder of the store holds, which its
/// own name starts with, as in `@scope+name@1.0.0`, and what follows it.
fn named(dir: &str) -> Option<(String, &str)> {
    match dir.strip_prefix('@') {
        Some(scoped) => {
            let (scope, rest) = scoped.split_once('+')?;
            let (name, rest) = rest.split_once('@')?;
            Some((format!("@{scope}/{name}"), rest))
        }
        None => dir.split_once('@').map(|(name, rest)| (name.into(), rest)),
    }
}

/// What both lockfiles say, and what has been found to match them.
struct Packages<'a> {
    t: &'a Tree,
    /// The workspace's `node_modules/.pnpm`.
    store: PathBuf,
    /// The lockfile Git tracks.
    expected: Lockfile,
    /// The one pnpm installed from.
    installed: Lockfile,
    /// Each folder of the store, with the package folder in it, or why not.
    folders: BTreeMap<PathBuf, Result<PathBuf, String>>,
    /// Each folder a link leads to that may be a project of the workspace.
    projects: BTreeMap<PathBuf, bool>,
}
impl Packages<'_> {
    /// The package folder in one folder of the store, such as
    /// `.pnpm/vue@3.5.22/node_modules/vue`, once its package is one that
    /// both lockfiles list.
    fn package(&mut self, folder: &Path) -> Result<PathBuf> {
        if let Some(found) = self.folders.get(folder) {
            return found.clone().map_err(|code| anyhow::anyhow!(code));
        }
        let found = self.read(folder);
        let kept = found
            .as_ref()
            .map(Clone::clone)
            .map_err(crate::policy::code);
        self.folders.insert(folder.into(), kept);
        found
    }
    fn read(&self, folder: &Path) -> Result<PathBuf> {
        let dir = folder.file_name().and_then(|s| s.to_str());
        let (name, rest) = dir.and_then(named).context("unknown_package")?;
        let package = folder.join("node_modules").join(&name);
        let meta = json(&package.join("package.json"))
            .ok()
            .context("unknown_package")?;
        let version = meta["version"].as_str().context("installed_version")?;
        // A long name ends in a hash in place of the rest of it.
        let after = rest.strip_prefix(version);
        ensure!(
            meta["name"] == name.as_str()
                && after.is_some_and(|s| s.is_empty() || s.starts_with('_')),
            "installed_version"
        );
        self.listed(&name, version)?;
        Ok(package)
    }
    /// A package that pnpm unpacked in the store.
    fn unpacked(&mut self, package: &Path, name: &str, version: &str) -> Result<()> {
        if let Some(found) = self.folders.get(package) {
            return found
                .clone()
                .map(drop)
                .map_err(|code| anyhow::anyhow!(code));
        }
        let found = json(&package.join("package.json"))
            .ok()
            .filter(|meta| meta["name"] == name && meta["version"] == version)
            .context("installed_version")
            .and_then(|_| self.listed(name, version));
        let kept = found
            .as_ref()
            .map(|_| package.to_owned())
            .map_err(crate::policy::code);
        self.folders.insert(package.into(), kept);
        found
    }
    /// Both lockfiles list this package with the same download, and it comes
    /// from a registry with a hash of its contents.
    fn listed(&self, name: &str, version: &str) -> Result<()> {
        let key = format!("{name}@{version}");
        let ours = self.installed.packages.get(&key);
        ensure!(
            ours.is_some_and(|r| registry(r)) && self.expected.packages.get(&key) == ours,
            "lock_mismatch"
        );
        Ok(())
    }
    /// The package folder or project that a link leads to, `exact`ly, or
    /// that a file is in.
    fn folder(&mut self, place: &Path, exact: bool) -> Result<PathBuf> {
        if let Ok(below) = place.strip_prefix(&self.store) {
            let parts = parts(below);
            let [dir, "node_modules", ..] = parts[..] else {
                anyhow::bail!("unsafe_entry")
            };
            let folder = self.store.join(dir);
            let package = self.package(&folder)?;
            let inside = if exact {
                place == package
            } else {
                place.starts_with(&package)
            };
            ensure!(inside, "unsafe_entry");
            return Ok(package);
        }
        let t = self.t;
        let mut above = place.ancestors().take_while(|p| p.starts_with(&t.path));
        let project = if exact {
            above.next().filter(|p| self.project(p))
        } else {
            above.find(|p| self.project(p))
        };
        Ok(project.context("unsafe_entry")?.into())
    }
    /// A project of the workspace: a folder outside every `node_modules`
    /// with a package file that Git tracks.
    fn project(&mut self, dir: &Path) -> bool {
        if let Some(known) = self.projects.get(dir) {
            return *known;
        }
        let inside = dir
            .strip_prefix(&self.t.path)
            .is_ok_and(|rel| !rel.components().any(|c| c.as_os_str() == "node_modules"));
        let known = inside && self.t.tracked(&dir.join("package.json")).is_ok();
        self.projects.insert(dir.into(), known);
        known
    }
    /// A command in `.bin`. pnpm writes each as a short shell script that
    /// runs a file of a package, and names that file in its last line. The
    /// package has to name the file for this command.
    fn command(&mut self, shim: &Path, command: &str) -> Result<bool> {
        const UNSAFE: &str = "unsafe_entry";
        let text = disk::read(shim, 64 * 1024).ok();
        let text = text
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .context(UNSAFE)?;
        let last = text.trim_end().lines().last();
        let to = last.and_then(|line| line.strip_prefix("# cmd-shim-target="));
        let to = to
            .filter(|_| text.starts_with("#!/bin/sh\n"))
            .context(UNSAFE)?;
        let file = land(shim.parent().context(UNSAFE)?, Path::new(to)).context(UNSAFE)?;
        let folder = self.folder(&file, false)?;
        let meta = json(&folder.join("package.json")).ok().context(UNSAFE)?;
        let name = meta["name"].as_str().unwrap_or_default();
        // A package with one command names it after itself.
        let named = match &meta["bin"] {
            Value::String(file) if name.rsplit('/').next() == Some(command) => Some(file.as_str()),
            Value::Object(commands) => commands.get(command).and_then(Value::as_str),
            _ => None,
        };
        let named = named.and_then(|f| land(&folder, Path::new(f)));
        ensure!(named == Some(file), UNSAFE);
        Ok(true)
    }
}

/// Whether a package came from a registry with a hash of its contents, so
/// pnpm can download the same files again.
fn registry(resolution: &str) -> bool {
    let hash = resolution.strip_prefix("{integrity: sha512-");
    let hash = hash.and_then(|s| s.strip_suffix('}'));
    hash.is_some_and(|h| {
        !h.is_empty()
            && h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
    })
}

/// What a pnpm lockfile says: the projects it installs for, and where each
/// package came from.
#[derive(Debug, Default)]
struct Lockfile {
    importers: BTreeSet<String>,
    /// Each package as `name@version`, with its `resolution` as pnpm wrote it.
    packages: BTreeMap<String, String>,
}
impl Lockfile {
    fn read(path: &Path) -> Result<Self> {
        let text = disk::read(path, LOCKFILE).ok().context(UNREADABLE)?;
        String::from_utf8(text)
            .ok()
            .and_then(|text| Self::parse(&text))
            .context(UNREADABLE)
    }
    /// pnpm writes its lockfile in a fixed shape: a key at the start of a
    /// line for each part, and two spaces before each entry of a part. Only
    /// that shape is read, line by line. The file may hold more than one
    /// document, and a lockfile in any other shape can't be read at all.
    fn parse(text: &str) -> Option<Self> {
        let mut found = Self::default();
        let mut version = false;
        let mut part = "";
        let mut package: Option<String> = None;
        let mut twice = BTreeSet::new();
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if !line.starts_with(' ') {
                // A part of a document, or the line that starts one. Every
                // document has to be of the version this reads.
                if line.starts_with("lockfileVersion:") {
                    if line != "lockfileVersion: '9.0'" {
                        return None;
                    }
                    version = true;
                }
                part = line.strip_suffix(':').unwrap_or("");
                package = None;
                continue;
            }
            let entry = line.strip_prefix("  ").filter(|s| !s.starts_with(' '));
            match (part, entry) {
                ("importers", Some(entry)) => {
                    let name = entry.strip_suffix(':').or(entry.strip_suffix(": {}"))?;
                    found.importers.insert(unquote(name)?);
                }
                ("packages", Some(entry)) => {
                    package = Some(unquote(entry.strip_suffix(':')?)?);
                }
                ("packages", None) => {
                    let Some(resolution) = line.strip_prefix("    resolution: ") else {
                        continue;
                    };
                    let key = package.take()?;
                    let earlier = found.packages.insert(key.clone(), resolution.into());
                    if earlier.is_some_and(|r| r != resolution) {
                        twice.insert(key);
                    }
                }
                _ => {}
            }
        }
        // A package listed twice in different ways is in neither.
        for key in twice {
            found.packages.remove(&key);
        }
        version.then_some(found)
    }
}
/// A key as pnpm writes it: bare, or in single quotes when it has to be.
fn unquote(key: &str) -> Option<String> {
    if let Some(inner) = key.strip_prefix('\'').and_then(|k| k.strip_suffix('\'')) {
        let text = inner.replace("''", "'");
        return (!inner.replace("''", "").contains('\'')).then_some(text);
    }
    let plain = !key.is_empty() && !key.contains(['\'', '"', '#', ' ', '{', '[', ',']);
    plain.then(|| key.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "\
---
lockfileVersion: '9.0'

importers:

  .:
    configDependencies: {}

packages:

  '@pnpm/exe@12.8.1':
    resolution: {integrity: sha512-AAAA}

---
lockfileVersion: '9.0'

settings:
  autoInstallPeers: true

importers:

  .:
    devDependencies:
      vite:
        specifier: 8.4.4
        version: 8.4.4

  packages/util: {}

packages:

  '@vue/shared@3.5.22':
    resolution: {integrity: sha512-BBBB}

  vite@8.4.4:
    resolution: {integrity: sha512-CCCC}
    engines: {node: ^20.19.0 || >=22.12.0}
    hasBin: true

  local@1.0.0:
    resolution: {directory: ../local, type: directory}

snapshots:

  vite@8.4.4:
    optional: true
";

    #[test]
    fn reads_the_parts_of_a_lockfile_that_say_where_packages_came_from() {
        let lock = Lockfile::parse(LOCK).unwrap();
        let importers: Vec<_> = lock.importers.iter().map(String::as_str).collect();
        assert_eq!(importers, [".", "packages/util"]);
        assert_eq!(lock.packages["vite@8.4.4"], "{integrity: sha512-CCCC}");
        assert!(registry(&lock.packages["@vue/shared@3.5.22"]));
        assert!(registry(&lock.packages["@pnpm/exe@12.8.1"]));
        assert!(!registry(&lock.packages["local@1.0.0"]));
        assert_eq!(lock.packages.len(), 4);
    }

    #[test]
    fn a_lockfile_in_another_shape_is_not_read() {
        for text in [
            // No version this reader knows.
            "lockfileVersion: '6.0'\n\npackages:\n\n  a@1.0.0:\n    resolution: {integrity: sha512-A}\n",
            // An entry in another style.
            "lockfileVersion: '9.0'\n\npackages:\n\n  a@1.0.0: {resolution: {integrity: sha512-A}}\n",
            // A key in double quotes.
            "lockfileVersion: '9.0'\n\npackages:\n\n  \"a@1.0.0\":\n    resolution: {integrity: sha512-A}\n",
        ] {
            assert!(Lockfile::parse(text).is_none(), "{text}");
        }
        let twice = format!(
            "{LOCK}---\nlockfileVersion: '9.0'\n\npackages:\n\n  vite@8.4.4:\n    resolution: {{integrity: sha512-DDDD}}\n"
        );
        assert!(
            !Lockfile::parse(&twice)
                .unwrap()
                .packages
                .contains_key("vite@8.4.4")
        );
    }

    #[test]
    fn names_a_store_folder_by_the_package_it_holds() {
        assert_eq!(named("vue@3.5.22"), Some(("vue".into(), "3.5.22")));
        assert_eq!(
            named("@vue+server-renderer@3.5.22_vue@3.5.22"),
            Some(("@vue/server-renderer".into(), "3.5.22_vue@3.5.22"))
        );
        assert_eq!(named("lock.yaml"), None);
        assert_eq!(named("@scope"), None);
    }

    #[test]
    fn works_out_links_without_following_them() {
        let dir = Path::new("/w/packages/web/node_modules");
        assert_eq!(
            land(
                dir,
                Path::new("../../../node_modules/.pnpm/vue@3.5.22/node_modules/vue")
            ),
            Some("/w/node_modules/.pnpm/vue@3.5.22/node_modules/vue".into())
        );
        assert_eq!(land(dir, Path::new("/etc")), None);
        assert_eq!(land(Path::new("/w"), Path::new("../../..")), None);
    }
}
