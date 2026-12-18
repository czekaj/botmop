//! Find repositories when nobody names one.
use crate::{disk, git, journal};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const FILE: &str = "folders.json";
/// Git keeps a record of each linked worktree in this folder.
const LINKED: &str = ".git/worktrees";

/// The project folders this person saved, or `None` before their first choice.
pub fn saved(dir: &Path) -> Result<Option<BTreeSet<PathBuf>>> {
    let path = dir.join(FILE);
    if disk::vacant(&path) {
        return Ok(None);
    }
    let folders = disk::read(&path, 1024 * 1024)
        .and_then(|text| Ok(serde_json::from_slice(&text)?))
        .with_context(|| format!("cannot read {}", path.display()))?;
    Ok(Some(folders))
}
pub fn save(dir: &Path, folders: &BTreeSet<PathBuf>) -> Result<()> {
    journal::store(dir, FILE, folders)
}
/// Check a folder before saving it.
pub fn choose(path: &Path) -> Result<PathBuf> {
    let folder = path
        .canonicalize()
        .with_context(|| format!("cannot open {}", path.display()))?;
    ensure!(
        folder.is_dir() && disk::valid_path(&folder),
        "{} is not a supported folder",
        path.display()
    );
    let home = env::home_dir().and_then(|p| p.canonicalize().ok());
    ensure!(
        home.is_none_or(|home| !home.starts_with(&folder)),
        "choose the folder that holds your projects, not your whole home folder"
    );
    Ok(folder)
}

#[derive(Debug, Default)]
pub struct Found {
    pub repos: BTreeSet<PathBuf>,
    /// What couldn't be read. The rest still counts.
    pub warnings: BTreeSet<String>,
}
impl Found {
    fn warn(&mut self, path: &Path, reason: &str) {
        self.warnings
            .insert(format!("{} · {reason}", path.display()));
    }
    fn add(&mut self, dir: &Path) {
        match git::primary(dir) {
            Ok(repo) => {
                self.repos.insert(repo);
            }
            Err(e) => {
                let reason = format!("{e:#}");
                let unreadable = reason.starts_with("git ");
                self.warn(
                    dir,
                    if unreadable {
                        "Git cannot read this repository"
                    } else {
                        &reason
                    },
                );
            }
        }
    }
    /// List folders that contain `marker`, without entering repositories.
    fn look(&mut self, root: &Path, depth: usize, marker: &str, folder: bool) -> Vec<PathBuf> {
        let mut matches = vec![];
        let entries = walkdir::WalkDir::new(root)
            .max_depth(depth)
            .follow_root_links(false)
            .into_iter()
            .filter_entry(|e| {
                e.depth() < 2 || !e.path().parent().is_some_and(|p| p.join(".git").exists())
            });
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    let reason = e.io_error().map(ToString::to_string);
                    self.warn(
                        e.path().unwrap_or(root),
                        &reason.unwrap_or_else(|| "cannot be read".into()),
                    );
                    continue;
                }
            };
            if !entry.file_type().is_dir() {
                continue;
            }
            match entry.path().join(marker).symlink_metadata() {
                Ok(m) if m.is_dir() == folder => matches.push(entry.into_path()),
                Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                    self.warn(entry.path(), &e.to_string());
                }
                _ => {}
            }
        }
        matches
    }
}

/// Look in the current repository, Codex storage, `~/dev` and saved folders.
/// `progress` hears how many repositories there are so far.
pub fn find(state: &Path, progress: &mut dyn FnMut(usize)) -> Result<Found> {
    let home = env::home_dir().context("no home directory")?;
    let mut found = Found::default();
    let here = env::current_dir()?;
    if here.ancestors().any(|p| p.join(".git").exists()) {
        found.add(&here);
    }
    let codex = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"))
        .join("worktrees");
    let mut dirs = vec![];
    if codex.is_dir() {
        dirs.extend(found.look(&codex, 3, ".git", false));
    }
    let dev = home.join("dev");
    if dev.is_dir() {
        dirs.extend(found.look(&dev, 2, LINKED, true));
    }
    match saved(state) {
        Ok(folders) => {
            for folder in folders.into_iter().flatten() {
                dirs.extend(found.look(&folder, 2, LINKED, true));
            }
        }
        Err(e) => {
            found.warnings.insert(format!("{e:#}"));
        }
    }
    for dir in dirs {
        found.add(&dir);
        progress(found.repos.len());
    }
    Ok(found)
}

/// Common project folders that hold worktrees and aren't searched yet. This
/// leaves out Documents, where macOS would ask for permission.
pub fn suggest(state: &Path) -> Vec<PathBuf> {
    const NAMES: [&str; 14] = [
        "code",
        "dev",
        "developer",
        "development",
        "git",
        "github",
        "projects",
        "repos",
        "repositories",
        "source",
        "src",
        "work",
        "workspace",
        "workspaces",
    ];
    let Some(home) = env::home_dir() else {
        return vec![];
    };
    let mut known = saved(state).ok().flatten().unwrap_or_default();
    known.extend(home.join("dev").canonicalize());
    let folders: BTreeSet<_> = fs::read_dir(&home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| NAMES.contains(&e.file_name().to_string_lossy().to_lowercase().as_str()))
        .filter_map(|e| choose(&e.path()).ok())
        .filter(|p| !known.contains(p))
        .filter(|p| !Found::default().look(p, 2, LINKED, true).is_empty())
        .collect();
    folders.into_iter().collect()
}
