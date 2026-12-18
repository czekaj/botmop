//! Only operate on worktrees Git registers in both directions.
use crate::disk::{self, Identity};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
};

fn command(dir: &Path) -> Command {
    let mut c = Command::new("git");
    for (k, _) in env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            c.env_remove(k);
        }
    }
    c.current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.splitIndex=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "core.excludesFile=/dev/null",
        ]);
    c
}
/// The file that lists what this person ignores in every project, such as
/// `.DS_Store`. Reading it doesn't apply any other personal setting.
fn personal_ignores() -> &'static OsStr {
    static FILE: OnceLock<OsString> = OnceLock::new();
    FILE.get_or_init(|| {
        let mut c = Command::new("git");
        for (k, _) in env::vars_os() {
            let name = k.to_string_lossy();
            if name.starts_with("GIT_")
                && !matches!(
                    name.as_ref(),
                    "GIT_CONFIG_GLOBAL" | "GIT_CONFIG_SYSTEM" | "GIT_CONFIG_NOSYSTEM"
                )
            {
                c.env_remove(k);
            }
        }
        // No repository starts at the root folder, so this skips theirs.
        let answer = c
            .current_dir("/")
            .stdin(Stdio::null())
            .args(["config", "--includes", "--type=path", "--get"])
            .arg("core.excludesFile")
            .output();
        match answer {
            Ok(r) if r.status.success() => {
                OsStr::from_bytes(r.stdout.strip_suffix(b"\n").unwrap_or(&r.stdout)).into()
            }
            // Git uses this file when the setting is missing.
            Ok(r) if r.status.code() == Some(1) => env::var_os("XDG_CONFIG_HOME")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .or_else(|| Some(env::home_dir()?.join(".config")))
                .map_or("/dev/null".into(), |p| p.join("git/ignore").into()),
            _ => "/dev/null".into(),
        }
    })
}
pub(crate) fn run(dir: &Path, args: &[&str]) -> Result<String> {
    finish(command(dir), dir, args)
}
fn finish(mut c: Command, dir: &Path, args: &[&str]) -> Result<String> {
    let r = c
        .arg("--literal-pathspecs")
        .args(args)
        .output()
        .context("could not start Git")?;
    ensure!(
        r.status.success(),
        "git {} failed in {}",
        args[0],
        dir.display()
    );
    Ok(String::from_utf8(r.stdout)?)
}
pub fn primary(dir: &Path) -> Result<PathBuf> {
    let common = PathBuf::from(
        run(
            dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?
        .trim_end_matches('\n'),
    );
    ensure!(
        common.file_name().is_some_and(|x| x == ".git"),
        "expected a non-bare repository"
    );
    disk::identity(&common)?;
    let repo = common.parent().context("missing primary checkout")?;
    ensure!(disk::valid_path(repo), "unsupported repository path");
    Ok(repo.into())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tree {
    pub repo: PathBuf,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: String,
    pub admin: PathBuf,
    pub root_id: Identity,
    pub admin_id: Identity,
    pub repo_id: Identity,
    pub locked: bool,
    pub owner: Owner,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    Codex,
    Claude,
    Git,
    Unknown,
}
impl Owner {
    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Git => "Git",
            Self::Unknown => "Unknown",
        }
    }
}
fn owner(path: &Path, admin: &Path) -> Result<Owner> {
    let mut codex = path.components().any(|c| c.as_os_str() == ".codex")
        || env::var_os("CODEX_HOME")
            .is_some_and(|p| path.starts_with(PathBuf::from(p).join("worktrees")));
    let mut claude = path.components().any(|c| c.as_os_str() == ".claude");
    for e in fs::read_dir(admin)? {
        let name = e?.file_name().to_string_lossy().to_lowercase();
        codex |= name.contains("codex");
        claude |= name.contains("claude");
    }
    Ok(match (codex, claude) {
        (true, true) => Owner::Unknown,
        (true, false) => Owner::Codex,
        (false, true) => Owner::Claude,
        _ => Owner::Git,
    })
}

fn records(repo: &Path) -> Result<Vec<String>> {
    let raw = run(repo, &["worktree", "list", "--porcelain", "-z"])?;
    let mut records = raw.split("\0\0").filter(|s| !s.is_empty());
    let main = records.next().context("no primary checkout")?;
    ensure!(
        main.split('\0').next() == Some(&format!("worktree {}", repo.display())),
        "primary path mismatch"
    );
    Ok(records.map(str::to_owned).collect())
}
/// Each worktree is read when the caller asks for it, so a scan can count
/// them as it goes.
pub fn list(repo: &Path) -> Result<impl Iterator<Item = Result<Tree>> + '_> {
    Ok(records(repo)?.into_iter().map(move |r| parse(repo, &r)))
}
/// Inspect only the worktrees whose path matches.
fn matching(repo: &Path, test: impl Fn(&Path) -> bool) -> Result<Vec<Tree>> {
    let path = |r: &str| {
        Some(PathBuf::from(
            r.split('\0').next()?.strip_prefix("worktree ")?,
        ))
    };
    Ok(records(repo)?
        .iter()
        .filter(|r| path(r).is_some_and(|p| test(&p)))
        .filter_map(|r| parse(repo, r).ok())
        .collect())
}
fn parse(repo: &Path, record: &str) -> Result<Tree> {
    let field = |key: &str| record.split('\0').find_map(|line| line.strip_prefix(key));
    let path = PathBuf::from(field("worktree ").context("missing worktree path")?);
    ensure!(
        disk::valid_path(&path) && path != repo && !repo.starts_with(&path),
        "invalid linked path"
    );
    let root_id = disk::identity(&path)
        .with_context(|| format!("unavailable checkout {}", path.display()))?;
    let admin = PathBuf::from(
        String::from_utf8(disk::read(&path.join(".git"), 8192)?)?
            .trim_end_matches('\n')
            .strip_prefix("gitdir: ")
            .context("unexpected .git pointer")?,
    );
    let common = repo.join(".git");
    ensure!(
        admin.parent() == Some(common.join("worktrees").as_path()),
        "foreign or relative Git registration"
    );
    let admin_id = disk::identity(&admin)?;
    let repo_id = disk::identity(&common)?;
    let back = String::from_utf8(disk::read(&admin.join("gitdir"), 8192)?)?;
    ensure!(
        Path::new(back.trim_end_matches('\n')) == path.join(".git") && primary(&path)? == repo,
        "registration mismatch"
    );
    let head = field("HEAD ").context("unborn branch")?.to_owned();
    ensure!(
        head.len() >= 40 && head.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid commit"
    );
    let branch = field("branch refs/heads/").map(str::to_owned);
    let locked = field("locked").is_some() || !disk::vacant(&admin.join("locked"));
    let owner = owner(&path, &admin)?;
    Ok(Tree {
        repo: repo.into(),
        path,
        admin,
        head,
        branch,
        locked,
        owner,
        root_id,
        admin_id,
        repo_id,
    })
}
impl Tree {
    pub fn id(&self) -> String {
        format!("W{}", crate::id(self.admin.as_os_str().as_encoded_bytes()))
    }
    pub fn refresh(&self) -> Result<Self> {
        lookup(&self.repo, &self.path)
    }
    pub fn check(&self) -> Result<()> {
        ensure!(!self.locked, "locked");
        for p in [
            "MERGE_HEAD",
            "REVERT_HEAD",
            "CHERRY_PICK_HEAD",
            "rebase-apply",
            "rebase-merge",
            "sequencer",
            "BISECT_START",
            "index.lock",
            "HEAD.lock",
            "config.worktree.lock",
        ] {
            ensure!(disk::vacant(&self.admin.join(p)), "git_operation");
        }
        let config = run(&self.path, &["config", "--name-only", "--list", "-z"])?;
        for key in config.split('\0') {
            let k = key.to_ascii_lowercase();
            ensure!(
                !k.starts_with("filter.")
                    && (!k.starts_with("submodule.") || k == "submodule.recurse")
                    && !k.starts_with("include")
                    && !matches!(
                        k.as_str(),
                        "core.worktree"
                            | "core.sparsecheckout"
                            | "core.ignorestat"
                            | "core.sshcommand"
                            | "core.fsmonitorhookversion"
                    ),
                "unsupported_git_config"
            );
        }
        ensure!(disk::vacant(&self.path.join(".gitmodules")), "submodule");
        let files = run(&self.path, &["ls-files", "-v", "--stage", "-z"])?;
        ensure!(
            files
                .split_terminator('\0')
                .all(|s| s.starts_with("H ") && !s.starts_with("H 160000")),
            "hidden_index"
        );
        // Generated folders still have to be ignored by the project itself,
        // and removing a whole worktree still refuses every extra file.
        let mut c = command(&self.path);
        let mut ignores = OsString::from("core.excludesFile=");
        ignores.push(personal_ignores());
        c.arg("-c").arg(ignores);
        let status = finish(
            c,
            &self.path,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
        )?;
        ensure!(status.is_empty(), "local_changes");
        ensure!(
            run(&self.path, &["rev-parse", "HEAD"])?.trim() == self.head,
            "head_changed"
        );
        Ok(())
    }
    pub fn ignored(&self, rel: &Path) -> Result<()> {
        let s = rel.to_str().context("unsupported name")?;
        ensure!(
            run(&self.path, &["ls-files", "-z", "--", s])?.is_empty(),
            "tracked_output"
        );
        ensure!(
            !s.starts_with(':')
                && command(&self.path)
                    .args(["check-ignore", "-q", "--", s])
                    .output()?
                    .status
                    .success(),
            "not_ignored"
        );
        Ok(())
    }
    pub fn tracked(&self, path: &Path) -> Result<()> {
        let rel = path
            .strip_prefix(&self.path)?
            .to_str()
            .context("invalid path")?;
        run(&self.path, &["ls-files", "--error-unmatch", "--", rel])?;
        Ok(())
    }
    /// Tracked files under a folder, relative to the worktree.
    pub fn files(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let rel = dir
            .strip_prefix(&self.path)?
            .to_str()
            .context("invalid path")?;
        let scope = if rel.is_empty() { "." } else { rel };
        let list = run(&self.path, &["ls-files", "-z", "--", scope])?;
        Ok(list.split_terminator('\0').map(PathBuf::from).collect())
    }
    /// A clean status alone can hide ignored data, empty directories, or
    /// files whose bytes differ from the index after Git normalization.
    /// `generated` lists the only extra folders allowed, with their digests.
    pub fn pristine(&self, generated: &BTreeMap<PathBuf, String>) -> Result<String> {
        use sha1::{Digest, Sha1};
        self.check()?;
        ensure!(
            self.owner == Owner::Git && self.branch.is_some(),
            "owner_or_branch"
        );
        let expected = run(&self.path, &["ls-tree", "-r", "-z", "HEAD"])?;
        let mut files = BTreeSet::new();
        let mut dirs = BTreeSet::new();
        for line in expected.split_terminator('\0') {
            let (meta, name) = line.split_once('\t').context("invalid Git tree")?;
            let rel = Path::new(name);
            ensure!(
                disk::valid_path(rel) && !rel.is_absolute() && meta.starts_with("100"),
                "non_regular_tracked_file"
            );
            let content = disk::read(&self.path.join(rel), 128 * 1024 * 1024)?;
            let mut h = Sha1::new();
            h.update(format!("blob {}\0", content.len()));
            h.update(content);
            ensure!(
                meta.ends_with(&format!("{:x}", h.finalize())),
                "tracked_content_changed"
            );
            files.insert(rel);
            dirs.extend(rel.ancestors().skip(1));
        }
        for (rel, digest) in generated {
            ensure!(
                disk::manifest(&self.path.join(rel))?.matches(digest),
                "generated_files_changed"
            );
        }
        let manifest = disk::checkout(&self.path, &|rel| generated.contains_key(rel))?;
        for e in &manifest.entries {
            if !e.relative.as_os_str().is_empty() {
                ensure!(
                    if e.directory {
                        dirs.contains(e.relative.as_path())
                    } else {
                        files.remove(e.relative.as_path())
                    },
                    "extra_files"
                );
            }
        }
        ensure!(files.is_empty(), "missing_files");
        Ok(manifest.digest)
    }
}
pub fn lookup(repo: &Path, path: &Path) -> Result<Tree> {
    matching(repo, |p| p == path)?
        .pop()
        .context("worktree registration unavailable")
}
/// Find the worktree that holds a folder.
pub fn containing(repo: &Path, folder: &Path) -> Result<Tree> {
    matching(repo, |p| folder.starts_with(p))?
        .into_iter()
        .max_by_key(|t| t.path.as_os_str().len())
        .context("worktree registration unavailable")
}
