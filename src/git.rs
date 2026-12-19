//! Only operate on worktrees Git registers in both directions.
use crate::disk::{self, Identity};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{OnceLock, mpsc},
    time::{Duration, Instant},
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
/// What a comparison with a project's main branch rests on, one to a line:
/// each branch here and on a remote with its full name, the commit it names
/// now and, for a name that stands for another branch, that branch. The last
/// line is `HEAD` with the branch the main checkout is on.
pub fn tips(repo: &Path) -> Result<String> {
    let format = "--format=%(refname) %(objectname) %(symref)";
    let places = ["refs/heads", "refs/remotes"];
    let mut listed = run(repo, &["for-each-ref", format, places[0], places[1]])?;
    let checked_out = run(repo, &["symbolic-ref", "--short", "-q", "HEAD"]);
    listed.push_str("HEAD ");
    listed.push_str(checked_out.as_deref().map_or("", str::trim));
    listed.push('\n');
    Ok(listed)
}
/// The names a project's main branch can have, the likeliest first: the one
/// its remote names, `main`, `master` and the branch of the main checkout.
fn mains(listed: &str) -> Vec<&str> {
    let mut names = vec![];
    let mut checked_out = None;
    for line in listed.lines() {
        let mut parts = line.splitn(3, ' ');
        match (parts.next(), parts.next(), parts.next()) {
            (Some("refs/remotes/origin/HEAD"), _, Some(target)) => {
                names.extend(target.strip_prefix("refs/remotes/origin/"))
            }
            (Some("HEAD"), Some(branch), _) if !branch.is_empty() => checked_out = Some(branch),
            _ => {}
        }
    }
    names.extend(["main", "master"]);
    names.extend(checked_out);
    names
}
/// A number that changes when a comparison read from what [`tips`] printed
/// could come out differently: a branch that can be the main one appears,
/// moves or goes, a branch on a remote does, or the main checkout changes
/// branch. Another worktree's own branch moves without changing it.
pub fn basis(listed: &str) -> u64 {
    let names = mains(listed);
    let mut hash = DefaultHasher::new();
    for line in listed.lines() {
        let name = line.split(' ').next().unwrap_or("");
        let local = name.strip_prefix("refs/heads/");
        if local.is_none_or(|branch| names.contains(&branch)) {
            line.hash(&mut hash);
        }
    }
    hash.finish()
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
/// A checkout's own settings can make Git start a program, read settings
/// from another file or leave part of the checkout out. Git answers for a
/// checkout only where none of them is set. `git` is Git pointed at it.
fn plain_settings(git: Command, dir: &Path) -> Result<()> {
    let config = finish(git, dir, &["config", "--name-only", "--list", "-z"])?;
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
    Ok(())
}
/// Git can be told not to look at a file again, and then calls it unchanged
/// after an edit. A submodule is a repository of its own that the checkout's
/// Git doesn't answer for.
fn nothing_hidden(git: Command, dir: &Path) -> Result<()> {
    let files = finish(git, dir, &["ls-files", "-v", "--stage", "-z"])?;
    ensure!(
        files
            .split_terminator('\0')
            .all(|s| s.starts_with("H ") && !s.starts_with("H 160000")),
        "hidden_index"
    );
    Ok(())
}
/// Whether a folder is a checkout of exactly this commit: nothing in it is
/// changed, added or ignored. A build tool that fetches a dependency with Git
/// leaves such a folder, with a `.git` folder of its own. Git is pointed at
/// that one, so it can't answer for the worktree around it.
///
/// Its settings and its list of files are that folder's own too, and they get
/// the checks a worktree gets before Git is asked what changed. Otherwise a
/// filter set there would run, and a file marked to be skipped would pass as
/// unchanged after an edit.
pub fn exact(dir: &Path, commit: &str) -> Result<bool> {
    let store = dir.join(".git");
    if !store.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Ok(false);
    }
    let name = |p: &Path| p.to_str().map(str::to_owned).context("unsupported name");
    let (store, tree) = (name(&store)?, name(dir)?);
    let git = || {
        let mut c = command(dir);
        c.arg(format!("--git-dir={store}"))
            .arg(format!("--work-tree={tree}"));
        c
    };
    if plain_settings(git(), dir).is_err()
        || !disk::vacant(&dir.join(".gitmodules"))
        || nothing_hidden(git(), dir).is_err()
    {
        return Ok(false);
    }
    let options = ["--porcelain=v2", "--branch", "-z"];
    let every = ["--untracked-files=all", "--ignored"];
    let listed = finish(git(), dir, &[&["status"][..], &options, &every].concat())?;
    // A line that starts with `#` describes the checkout. Any other line is a
    // file that differs from the commit.
    let mut head = None;
    for line in listed.split(['\0', '\n']).filter(|line| !line.is_empty()) {
        let Some(note) = line.strip_prefix("# ") else {
            return Ok(false);
        };
        head = note.strip_prefix("branch.oid ").or(head);
    }
    Ok(head == Some(commit))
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
/// The commit each linked worktree is at now and the branch it is on, by its
/// folder.
pub type Heads = BTreeMap<PathBuf, (String, Option<String>)>;
/// Where a project's worktrees are now. One listing answers for all of them,
/// and for one on no branch nothing else says which commit it is at.
pub fn heads(repo: &Path) -> Result<Heads> {
    let field = |record: &str, key: &str| {
        let mut lines = record.split('\0');
        lines.find_map(|line| line.strip_prefix(key).map(str::to_owned))
    };
    let commit = |head: &String| head.len() >= 40 && head.bytes().all(|b| b.is_ascii_hexdigit());
    let found = records(repo)?;
    let found = found.iter().filter_map(|record| {
        let head = field(record, "HEAD ").filter(commit)?;
        let path = PathBuf::from(field(record, "worktree ")?);
        Some((path, (head, field(record, "branch refs/heads/"))))
    });
    Ok(found.collect())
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
        plain_settings(command(&self.path), &self.path)?;
        ensure!(disk::vacant(&self.path.join(".gitmodules")), "submodule");
        nothing_hidden(command(&self.path), &self.path)?;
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
    /// Which of these paths Git ignores here, in their order. One that Git
    /// can't be asked about counts as not ignored.
    pub fn ignores(&self, rels: &[&Path]) -> Vec<bool> {
        let names: Vec<_> = rels
            .iter()
            .map(|p| p.to_str().filter(|s| !s.starts_with(':')))
            .collect();
        let asked: Vec<&str> = names.iter().flatten().copied().collect();
        if asked.is_empty() {
            return vec![false; rels.len()];
        }
        // Git reads the names and prints the ones it ignores. It ends with
        // an error when it ignores none of them.
        let mut ask = command(&self.path);
        ask.args(["check-ignore", "--stdin", "-z"]);
        let input: String = asked.iter().map(|name| format!("{name}\0")).collect();
        let until = Instant::now() + History::PATIENCE;
        let listed = fed(ask, input.into_bytes(), until)
            .ok()
            .and_then(|printed| String::from_utf8(printed).ok())
            .unwrap_or_default();
        let ignored: Vec<&str> = listed.split('\0').collect();
        names
            .iter()
            .map(|name| name.is_some_and(|name| ignored.contains(&name)))
            .collect()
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
/// A commit a worktree has that its base branch doesn't.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Commit {
    pub id: String,
    pub time: u64,
    pub subject: String,
}
/// What a worktree holds, compared with the branch its project starts from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct History {
    /// The branch it is compared with, such as `main` or `origin/main`.
    pub base: String,
    /// How many commits it has that the base doesn't.
    pub ahead: usize,
    /// How many commits the base has that it doesn't.
    pub behind: usize,
    /// The newest of its own commits, at most `History::LISTED`.
    pub commits: Vec<Commit>,
    /// The base is the remote's branch as it was at the last fetch.
    pub remote: bool,
    /// Where the worktree's own commits stand on the base. Nothing when it
    /// has none, or when Botmop couldn't tell.
    pub landed: Option<Landed>,
    /// Where else its commits are when the base lacks them. Nothing when
    /// Botmop didn't look or couldn't tell.
    pub held: Option<Held>,
}
/// Where a worktree's own commits stand on its base branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Landed {
    /// The base holds the same files, so nothing here is missing from it.
    Same,
    /// The base has commits of its own that make the same changes, as after
    /// a squash, a rebase or a cherry-pick. A later commit may undo them.
    Merged,
    /// The base has neither.
    Missing,
}
/// Where commits are that the base branch lacks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Held {
    /// A branch on a remote holds all of them, as of the last fetch.
    Remote(String),
    /// No branch on a remote holds all of them. This computer has the only
    /// copy of this many: the ones that neither the base nor a branch on a
    /// remote holds. A remote may hold the rest, older or newer.
    Here(usize),
}
impl History {
    pub const LISTED: usize = 50;
    /// How long the search for the same changes on the base may take.
    const PATIENCE: Duration = Duration::from_secs(5);
    /// The most file names, in bytes, that the search is narrowed to.
    const NAMED: usize = 64 * 1024;
    /// The most commits that are compared with their twins on the base.
    const TWINS: usize = 512;
    /// The worktree has commits that Botmop didn't find on the base.
    pub fn unmerged(&self) -> bool {
        self.ahead > 0 && self.landed == Some(Landed::Missing)
    }
    /// Where else those commits are, in a sentence.
    pub fn elsewhere(&self) -> Option<String> {
        let them = if self.ahead == 1 { "it" } else { "them" };
        Some(match self.held.as_ref().filter(|_| self.unmerged())? {
            Held::Remote(name) => format!("{name} has {them} as of your last fetch."),
            Held::Here(only) if *only < self.ahead => {
                format!("Only this computer has {only} of them.")
            }
            Held::Here(_) => format!("Only this computer has {them}."),
        })
    }
    /// Where the worktree's own commits stand, in a sentence.
    pub fn standing(&self) -> Option<String> {
        let base = &self.base;
        Some(match self.landed {
            _ if self.ahead == 0 => format!("Every commit here is already in {base}."),
            Some(Landed::Same) => format!("Nothing here is missing from {base}."),
            Some(Landed::Merged) => format!("The same changes were merged into {base}."),
            Some(Landed::Missing) if self.remote => {
                format!("Not found in {base} as of your last fetch.")
            }
            Some(Landed::Missing) => format!("Not found in {base}."),
            None => format!("Botmop couldn't tell whether {base} has these changes."),
        })
    }
}
impl Tree {
    /// Compare this worktree with the project's main branch: the one its
    /// remote names, or `main`, `master` or the branch of the main checkout.
    /// Where a branch exists both here and on the remote, the closer one
    /// counts. Returns nothing when there is no such branch.
    ///
    /// Git runs in the main checkout and never in the worktree, where a
    /// running program would make the worktree look in use.
    pub fn history(&self) -> Result<Option<History>> {
        self.history_from(&tips(&self.repo)?)
    }
    /// This worktree at the commit and on the branch that [`heads`] found
    /// it. One that the listing lacks stays as it was.
    pub fn now(&self, heads: &Heads) -> Self {
        let Some((head, branch)) = heads.get(&self.path) else {
            return self.clone();
        };
        Self {
            head: head.clone(),
            branch: branch.clone(),
            ..self.clone()
        }
    }
    /// A number that changes when this worktree's comparison, read from what
    /// [`tips`] printed, could come out differently: what [`basis`] numbers,
    /// the worktree's own branch and the commit that branch names. A worktree
    /// on no branch is at a commit of its own, which counts in its place.
    pub fn basis(&self, listed: &str) -> u64 {
        let own = self.branch.as_ref().map(|b| format!("refs/heads/{b} "));
        let own = own.and_then(|own| listed.lines().find(|line| line.starts_with(&own)));
        let detached = self.branch.is_none().then_some(&self.head);
        let mut hash = DefaultHasher::new();
        (basis(listed), &self.branch, own, detached).hash(&mut hash);
        hash.finish()
    }
    /// The same, from what [`tips`] printed. Whoever keeps the answer can
    /// then tell with [`Tree::basis`] whether it still holds.
    pub fn history_from(&self, listed: &str) -> Result<Option<History>> {
        // Each branch with the commit it names now. Everything below compares
        // with that commit, so a branch that moves meanwhile changes nothing.
        let mut known = BTreeMap::new();
        for line in listed.lines() {
            let mut parts = line.splitn(3, ' ');
            let (name, commit) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            if name != "refs/remotes/origin/HEAD" && name != "HEAD" {
                known.insert(name, commit);
            }
        }
        let names = mains(listed);
        let own = self.branch.as_ref().map(|b| format!("refs/heads/{b}"));
        // The worktree's own branch may have a commit that was made after
        // the worktree was listed. Its commits are the branch's as it is now.
        let now = own.as_deref().and_then(|own| known.get(own));
        if let Some(&tip) = now.filter(|tip| **tip != self.head && !tip.is_empty()) {
            let moved = Self {
                head: tip.into(),
                ..self.clone()
            };
            return moved.history_from(listed);
        }
        let mut best: Option<(usize, usize, String, &str)> = None;
        for name in names {
            for base in [
                format!("refs/remotes/origin/{name}"),
                format!("refs/heads/{name}"),
            ] {
                let Some(&tip) = known
                    .get(base.as_str())
                    .filter(|_| own.as_ref() != Some(&base))
                else {
                    continue;
                };
                let range = format!("{tip}...{}", self.head);
                let counts = run(
                    &self.repo,
                    &["rev-list", "--left-right", "--count", &range, "--"],
                )?;
                let (behind, ahead) = counts
                    .trim()
                    .split_once('\t')
                    .context("unexpected commit count")?;
                let (behind, ahead) = (behind.parse()?, ahead.parse()?);
                if best.as_ref().is_none_or(|(least, ..)| ahead < *least) {
                    best = Some((ahead, behind, base, tip));
                }
            }
            if best.is_some() {
                break;
            }
        }
        let Some((ahead, behind, base, tip)) = best else {
            return Ok(None);
        };
        // A project's own settings could make Git start a signature checker.
        let log = command(&self.repo)
            .args(["--literal-pathspecs", "log", "-z", "--no-show-signature"])
            .arg(format!("--max-count={}", History::LISTED))
            .arg("--format=%h%x1f%ct%x1f%s")
            .arg(format!("{tip}..{}", self.head))
            .arg("--")
            .output()
            .context("could not start Git")?;
        ensure!(log.status.success(), "git log failed");
        let log = String::from_utf8_lossy(&log.stdout);
        let commits: Vec<Commit> = log
            .split_terminator('\0')
            .filter_map(|record| {
                let mut parts = record.splitn(3, '\x1f');
                Some(Commit {
                    id: parts.next()?.into(),
                    time: parts.next()?.parse().ok()?,
                    subject: crate::safe(parts.next()?),
                })
            })
            .collect();
        let landed = match ahead {
            0 => None,
            // What the commits are is known either way.
            _ => self.landed(tip, behind, &commits).unwrap_or(None),
        };
        let held = match landed {
            Some(Landed::Missing) => self.held(tip, listed),
            _ => None,
        };
        let remote = base.starts_with("refs/remotes/");
        let short = base
            .strip_prefix("refs/heads/")
            .or_else(|| base.strip_prefix("refs/remotes/"))
            .unwrap_or(&base);
        Ok(Some(History {
            base: crate::safe(short),
            ahead,
            behind,
            commits,
            remote,
            landed,
            held,
        }))
    }
    /// Look for a branch on a remote that holds every commit here that
    /// `base` lacks. Without one, count the commits that no remote holds.
    ///
    /// The remote's branches count as `listed` has them, which is what
    /// [`tips`] printed and the rest of the answer comes from. A branch that
    /// a fetch brings, moves or removes during the read is no part of it.
    fn held(&self, base: &str, listed: &str) -> Option<Held> {
        let until = Instant::now() + History::PATIENCE;
        let remote = |line: &&str| line.starts_with("refs/remotes/");
        let known: BTreeSet<&str> = listed.lines().filter(remote).collect();
        // Git says which branches hold the commit, in the listing's own
        // words. One that the listing doesn't have in those words came or
        // moved since.
        let mut refs = command(&self.repo);
        refs.args([
            "for-each-ref",
            "--format=%(refname) %(objectname) %(symref)",
        ])
        .arg(format!("--contains={}", self.head))
        .arg("refs/remotes");
        let holding = within(refs, until).ok()?;
        let holding = String::from_utf8_lossy(&holding);
        // A remote's `HEAD` is another name for one of its branches, and the
        // only name here that points at a name. A branch can end in `/HEAD`.
        let branch = holding
            .lines()
            .filter(|line| known.contains(line))
            .filter_map(|line| line.strip_suffix(' '))
            .filter_map(|line| line.split(' ').next())
            .find_map(|name| name.strip_prefix("refs/remotes/"));
        if let Some(name) = branch {
            return Some(Held::Remote(crate::safe(name)));
        }
        // No branch holds the newest commit. One may hold the older ones:
        // count what none of the listed commits holds. A remote can have
        // more branches than a command has room for, so Git reads them.
        let mut only = command(&self.repo);
        only.args(["rev-list", "--count", "--stdin", &self.head]);
        only.arg(format!("^{base}")).arg("--");
        let commits = known.iter().filter_map(|line| line.split(' ').nth(1));
        let others: String = commits.map(|commit| format!("^{commit}\n")).collect();
        let only = fed(only, others.into_bytes(), until).ok()?;
        let only: usize = String::from_utf8_lossy(&only).trim().parse().ok()?;
        (only > 0).then_some(Held::Here(only))
    }
    /// Where this worktree's own commits stand on `base`. Like `history`,
    /// this only reads and stays out of the worktree. Nothing when it can't
    /// tell in the time it has. `own` lists the worktree's commits.
    fn landed(&self, base: &str, behind: usize, own: &[Commit]) -> Result<Option<Landed>> {
        let until = Instant::now() + History::PATIENCE;
        let git = |args: &[&str]| {
            let mut c = command(&self.repo);
            c.arg("--literal-pathspecs").args(args);
            c
        };
        let trees = [
            format!("{base}^{{tree}}"),
            format!("{}^{{tree}}", self.head),
        ];
        let trees = within(git(&["rev-parse", &trees[0], &trees[1]]), until)?;
        let mut trees = trees.split(|b| *b == b'\n');
        let theirs = trees.next().filter(|tree| !tree.is_empty());
        // The same files on both sides, as after merging the base back in.
        if theirs.context("no tree to compare")? == trees.next().context("no tree to compare")? {
            return Ok(Some(Landed::Same));
        }
        // The base has no commit that the worktree lacks.
        if behind == 0 {
            return Ok(Some(Landed::Missing));
        }
        let ours = format!("{base}...{}", self.head);
        // A project's own settings must not start a program or change what
        // the two sides print.
        let plain = [
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--full-index",
            "--ignore-submodules=none",
            "--submodule=short",
            "--inter-hunk-context=0",
        ];
        // After a rebase or a cherry-pick each commit has a twin on the base.
        // A single commit is its own whole change, so the search below finds
        // its twin too.
        if own.len() > 1 {
            match self.twins(&ours, &plain, until)? {
                Some(true) => return Ok(Some(Landed::Merged)),
                Some(false) => {}
                None => return Ok(None),
            }
        }
        // A squash puts all of them in one commit. Compare what they change
        // together with each commit the base made to the same files.
        let mut names = git(&["diff", "--name-only", "-z", "--no-renames"]);
        names.args(["--ignore-submodules=none", &ours, "--"]);
        let names = within(names, until)?;
        if names.len() > History::NAMED {
            return Ok(None);
        }
        let paths: Vec<_> = names
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(OsStr::from_bytes)
            .collect();
        // Together the commits change nothing.
        if paths.is_empty() {
            return Ok(Some(Landed::Same));
        }
        // The base can change the lines around an edit before it takes the
        // squash. Git names a change by its edits alone, without the lines
        // around them and without their spaces, so the search goes by that.
        let mut whole = git(&["diff"]);
        whole.args(plain).args(["--unified=0", &ours, "--"]);
        // One change has one name. Without one, the change isn't a patch to
        // compare.
        let mut ids = self.patch_ids(whole, until)?;
        let (Some((whole, _)), true) = (ids.pop(), ids.is_empty()) else {
            return Ok(None);
        };
        let mut theirs = git(&["log", "-p", "--no-merges"]);
        theirs
            .args(["--no-show-signature", "--format=%H"])
            .args(plain)
            .arg("--unified=0")
            .arg(format!("{}..{base}", self.head))
            .arg("--")
            .args(&paths);
        let theirs = self.patch_ids(theirs, until)?.into_iter();
        let found: Vec<String> = theirs
            .filter(|(id, _)| *id == whole)
            .map(|(_, commit)| commit)
            .collect();
        if found.is_empty() {
            return Ok(Some(Landed::Missing));
        }
        // Such a name fits every commit that makes edits which look the same
        // anywhere in those files, such as the same number raised in a second
        // place. The squash makes the worktree's own edits: the same text to
        // the letter, at the same lines once the lines the base added and
        // removed above them are counted.
        let fork = within(git(&["merge-base", base, &self.head]), until)?;
        let fork = String::from_utf8_lossy(&fork);
        let fork = fork.lines().next().context("no commit in common")?;
        let places = |from: &str, to: &str| self.patch(&plain, from, to, &paths, until);
        let ours = places(fork, &self.head)?;
        // Whether a commit makes the same edits where nothing says at which
        // lines: the base moved or rewrote those very lines first.
        let mut unplaced = false;
        for commit in &found {
            let before = format!("{commit}^");
            // A commit that can't be read this way, such as a project's
            // first one, is no match. Running out of time is no answer.
            let read = places(fork, &before).and_then(|between| {
                let theirs = places(&before, commit)?;
                Ok(placed(&ours, &theirs, &between))
            });
            match read {
                Ok(Place::Same) => return Ok(Some(Landed::Merged)),
                Ok(Place::Unknown) => unplaced = true,
                Ok(Place::Elsewhere) => {}
                Err(_) => ensure!(Instant::now() < until, "Git took too long"),
            }
        }
        // Such a commit is the squash, or the same edit to other lines that
        // read alike. Neither its title nor the lines around it can say
        // which, so there is no answer.
        Ok((!unplaced).then_some(Landed::Missing))
    }
    /// What changes in these files from one commit to another, and where.
    fn patch(
        &self,
        plain: &[&str],
        from: &str,
        to: &str,
        paths: &[&OsStr],
        until: Instant,
    ) -> Result<Places> {
        // Without a file to name, Git would print every change.
        if paths.is_empty() {
            return Ok(Places::new());
        }
        let mut patch = command(&self.repo);
        patch.args(["--literal-pathspecs", "diff"]).args(plain);
        patch.args(["--unified=0", from, to, "--"]).args(paths);
        places(&within(patch, until)?).context("unexpected patch")
    }
    /// Whether each of the worktree's commits has a twin on the base that makes
    /// the same change, as after a rebase or a cherry-pick. `ours` names the
    /// two sides. Git pairs commits by a name that leaves out the spaces and
    /// the lines an edit is at. So the pairs are then compared to the letter
    /// and by their place, as a squash is. Nothing when there are more commits
    /// than Botmop compares, or when nothing says where a twin's edits are.
    fn twins(&self, ours: &str, plain: &[&str], until: Instant) -> Result<Option<bool>> {
        // Git marks a commit that has a twin on the other side with `=`.
        let marked = |side: &str| -> Result<Vec<String>> {
            let mut list = command(&self.repo);
            list.args(["rev-list", "--cherry-mark", side, ours, "--"]);
            let listed = within(list, until)?;
            let listed = String::from_utf8_lossy(&listed);
            Ok(listed.lines().map(str::to_owned).collect())
        };
        let own = marked("--right-only")?;
        if own.is_empty() || own.iter().any(|line| !line.starts_with('=')) {
            return Ok(Some(false));
        }
        let theirs = marked("--left-only")?;
        let twin = |line: &String| line.strip_prefix('=').map(str::to_owned);
        let own: Vec<String> = own.iter().filter_map(twin).collect();
        let theirs: Vec<String> = theirs.iter().filter_map(twin).collect();
        // One command names them all.
        if own.len() + theirs.len() > History::TWINS {
            return Ok(None);
        }
        let mut log = command(&self.repo);
        log.args(["log", "-p", "--no-walk=unsorted", "--no-show-signature"])
            .arg("--format=%H")
            .args(plain)
            .arg("--unified=0")
            .args(own.iter().chain(&theirs))
            .arg("--");
        let printed = within(log, until)?;
        // A commit's name is on a line of its own, before what it changes. No
        // line of a patch is a bare name.
        let mut patches: BTreeMap<&str, Vec<u8>> = BTreeMap::new();
        let mut commit = None;
        for line in printed.split(|b| *b == b'\n') {
            let named = std::str::from_utf8(line).ok();
            let named = named.and_then(|name| own.iter().chain(&theirs).find(|c| *c == name));
            if let Some(name) = named {
                patches.entry(name.as_str()).or_default();
                commit = Some(name.as_str());
            } else if let Some(patch) = commit.and_then(|name| patches.get_mut(name)) {
                patch.extend_from_slice(line);
                patch.push(b'\n');
            }
        }
        let mut changes = BTreeMap::new();
        for (commit, patch) in &patches {
            let Some(change) = places(patch) else {
                return Ok(None);
            };
            changes.insert(*commit, change);
        }
        let lettered = |ours: &Places, theirs: &Places| {
            ours.len() == theirs.len()
                && ours.iter().all(|(file, change)| {
                    theirs
                        .get(file)
                        .is_some_and(|other| other.text == change.text)
                })
        };
        let mut all = Some(true);
        for mine in &own {
            let Some(change) = changes.get(mine.as_str()) else {
                return Ok(Some(false));
            };
            let alike = |other: &&String| {
                let other = changes.get(other.as_str());
                other.is_some_and(|other| lettered(change, other))
            };
            let alike: Vec<&String> = theirs.iter().filter(alike).collect();
            if alike.is_empty() {
                return Ok(Some(false));
            }
            // The files this commit changes. A twin's parent differs from
            // this commit's parent in those files by what the base did to
            // them, and that says where the twin's edits have to be.
            let mut names = command(&self.repo);
            names
                .args(["diff-tree", "-r", "--no-commit-id", "--name-only", "-z"])
                .args(["--no-renames", "--ignore-submodules=none", mine, "--"]);
            let names = within(names, until)?;
            let paths: Vec<_> = names
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(OsStr::from_bytes)
                .collect();
            let before = format!("{mine}^");
            let mut place = Place::Elsewhere;
            for twin in alike {
                let read = self.patch(plain, &before, &format!("{twin}^"), &paths, until);
                match read.map(|between| placed(change, &changes[twin.as_str()], &between)) {
                    Ok(Place::Same) => {
                        place = Place::Same;
                        break;
                    }
                    Ok(Place::Unknown) => place = Place::Unknown,
                    Ok(Place::Elsewhere) => {}
                    // A commit that can't be read this way is no twin.
                    // Running out of time is no answer.
                    Err(_) => ensure!(Instant::now() < until, "Git took too long"),
                }
            }
            match place {
                Place::Same => {}
                Place::Elsewhere => return Ok(Some(false)),
                Place::Unknown => all = None,
            }
        }
        Ok(all)
    }
    /// The name `git patch-id` gives each change that `patch` prints, with
    /// the commit that makes it when `patch` names one. A change keeps its
    /// name when its lines move or its commit is rewritten.
    fn patch_ids(&self, mut patch: Command, until: Instant) -> Result<Vec<(String, String)>> {
        let mut patch = patch
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("could not start Git")?;
        let ids = patch
            .stdout
            .take()
            .context("no patch to read")
            .and_then(|out| {
                let mut name = command(&self.repo);
                name.args(["patch-id", "--stable"]).stdin(out);
                within(name, until)
            });
        // Stop the first program when the second one gave up, and wait for it
        // either way.
        if ids.is_err() {
            let _ = patch.kill();
        }
        let printed = patch.wait()?.success();
        let ids = ids?;
        ensure!(printed, "git could not print the patch");
        Ok(String::from_utf8_lossy(&ids)
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(id, commit)| (id.into(), commit.trim().into()))
            .collect())
    }
}
/// An edit in a patch without context: the old line it starts at, or follows
/// when it removes none, then how many lines it removes and adds.
type Edit = (u64, u64, u64);
/// What a patch printed without context does to one file.
#[derive(Debug, Default, PartialEq)]
struct Change {
    edits: Vec<Edit>,
    /// The lines it removes and adds as the patch prints them, with every
    /// space. For a file whose lines the patch doesn't print, what it says
    /// in their place: the two versions' names, or the new mode.
    text: Vec<u8>,
}
/// The changes a patch makes, each under the line that names its file.
type Places = BTreeMap<Vec<u8>, Change>;
/// Read what a patch printed without context changes in each file, and
/// where. Nothing when it isn't such a patch.
fn places(patch: &[u8]) -> Option<Places> {
    let mut files = Places::new();
    let mut file: Option<&[u8]> = None;
    // Whether the lines are an edit's own. Before the first edit they
    // describe the file.
    let mut edits = false;
    let mut versions: &[u8] = b"";
    for line in patch.split(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            files.insert(line.to_vec(), Change::default());
            (file, edits, versions) = (Some(line), false, b"");
            continue;
        }
        let Some(change) = file.and_then(|file| files.get_mut(file)) else {
            continue;
        };
        let mut keep = |lines: &[&[u8]]| {
            for line in lines {
                change.text.extend_from_slice(line);
                change.text.push(b'\n');
            }
        };
        if let Some(edit) = line.strip_prefix(b"@@ -") {
            // `@@ -12,3 +14,2 @@`, where a count of one is left out.
            let edit = std::str::from_utf8(edit).ok()?;
            let (old, rest) = edit.split_once(" +")?;
            let (new, _) = rest.split_once(" @@")?;
            let span = |range: &str| -> Option<(u64, u64)> {
                let (at, count) = range.split_once(',').unwrap_or((range, "1"));
                Some((at.parse().ok()?, count.parse().ok()?))
            };
            let ((at, removed), (_, added)) = (span(old)?, span(new)?);
            change.edits.push((at, removed, added));
            edits = true;
        } else if edits {
            // The last one can say that the file doesn't end in a line break.
            if matches!(line.first(), Some(b'-' | b'+' | b'\\')) {
                keep(&[line]);
            }
        } else if line.starts_with(b"index ") {
            versions = line;
        } else if line.starts_with(b"Binary files ") {
            // Only the two versions' names say what a change to such a file
            // is. For any other file they differ with the rest of the file.
            keep(&[versions, line]);
        } else if [
            &b"old mode "[..],
            b"new mode ",
            b"new file mode ",
            b"deleted file mode ",
        ]
        .iter()
        .any(|mode| line.starts_with(mode))
        {
            keep(&[line]);
        }
    }
    Some(files)
}
/// Where the edits of one change are, seen from another.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// At the same lines.
    Same,
    /// At other lines, or they aren't the same edits.
    Elsewhere,
    /// The same edits, where nothing says at which lines.
    Unknown,
}
/// Whether `theirs` makes the edits of `ours`, to the letter and at the same
/// lines. The two start from different versions of the files, and `between`
/// is what changed from ours to theirs.
fn placed(ours: &Places, theirs: &Places, between: &Places) -> Place {
    if ours.len() != theirs.len() {
        return Place::Elsewhere;
    }
    let mut all = Place::Same;
    for (file, mine) in ours {
        let Some(other) = theirs.get(file).filter(|other| other.text == mine.text) else {
            return Place::Elsewhere;
        };
        let moved = between.get(file).map_or(&[][..], |c| &c.edits);
        match aligned(&mine.edits, &other.edits, moved) {
            Place::Same => {}
            Place::Unknown => all = Place::Unknown,
            Place::Elsewhere => return Place::Elsewhere,
        }
    }
    all
}
/// Whether `theirs` edits the lines of one file that `ours` edits. `moved` is
/// what changed in the file from ours to theirs: its edits above a line shift
/// that line. Where it added lines at the very point ours adds lines, theirs
/// can be before, among or after them. Any other edit of `moved` that touches
/// the same lines leaves no place to compare.
fn aligned(ours: &[Edit], theirs: &[Edit], moved: &[Edit]) -> Place {
    // The first and the last line an edit can be at, seen from theirs.
    let place = |&(at, removed, _): &Edit| -> Option<(i64, i64)> {
        // The lines the edit removes, or the two lines it adds between.
        let last = at + removed.saturating_sub(1);
        let (mut shift, mut room) = (0, 0);
        for &(start, gone, came) in moved {
            let above = if gone > 0 {
                let end = start + gone - 1;
                let reach = if removed > 0 {
                    at.saturating_sub(1)
                } else {
                    at
                };
                if end <= reach {
                    true
                } else if start > last {
                    false
                } else {
                    return None;
                }
            } else if start < at {
                true
            } else if start >= last && (removed > 0 || start > at) {
                false
            } else if removed == 0 {
                room += came as i64;
                false
            } else {
                return None;
            };
            if above {
                shift += came as i64 - gone as i64;
            }
        }
        Some((at as i64 + shift, at as i64 + shift + room))
    };
    if ours.len() != theirs.len() {
        return Place::Elsewhere;
    }
    let mut all = Place::Same;
    for (mine, other) in ours.iter().zip(theirs) {
        if (mine.1, mine.2) != (other.1, other.2) {
            return Place::Elsewhere;
        }
        let theirs = other.0 as i64;
        match place(mine) {
            // Before or after the lines the base added at that very point.
            Some((first, last)) if theirs == first || theirs == last => {}
            // Among them. A squash doesn't put lines there by itself, and
            // lines that read alike can be other lines.
            Some((first, last)) if (first..last).contains(&theirs) => all = Place::Unknown,
            Some(_) => return Place::Elsewhere,
            None => all = Place::Unknown,
        }
    }
    all
}
/// Run Git and return what it printed. Git is stopped at `until`, so a search
/// through a long history can't hold up what waits for it.
fn within(mut c: Command, until: Instant) -> Result<Vec<u8>> {
    let child = c
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("could not start Git")?;
    answer(child, until)
}
/// The same for a command that reads `input`.
fn fed(mut c: Command, input: Vec<u8>, until: Instant) -> Result<Vec<u8>> {
    let mut child = c
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("could not start Git")?;
    let mut to = child.stdin.take().context("no input to write")?;
    // Git may end before it has read everything, and its answer says so.
    std::thread::spawn(move || {
        let _ = to.write_all(&input);
    });
    answer(child, until)
}
/// What a started command prints, if it ends in time.
fn answer(mut child: std::process::Child, until: Instant) -> Result<Vec<u8>> {
    let mut out = child.stdout.take().context("no output to read")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut printed = vec![];
        let _ = tx.send(out.read_to_end(&mut printed).map(|_| printed));
    });
    let printed = rx.recv_timeout(until.saturating_duration_since(Instant::now()));
    if printed.is_err() {
        let _ = child.kill();
    }
    let ended = child.wait()?;
    let printed = printed.context("Git took too long")??;
    ensure!(ended.success(), "git failed");
    Ok(printed)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_is_placed_by_the_lines_changed_above_it() {
        let patch = b"diff --git a/limits b/limits\nindex 1..2 100644\n--- a/limits\n+++ b/limits\n\
            @@ -4 +4 @@\n-wait: 1\n+wait:  2\n@@ -9,0 +10,2 @@ tail\n+x\n+y\n\\ No newline at end of file\n\
            diff --git a/logo b/logo\nindex 3..4 100644\nBinary files a/logo and b/logo differ\n\
            diff --git a/run b/run\nold mode 100644\nnew mode 100755\n";
        let read = places(patch).unwrap();
        let limits = &read[&b"diff --git a/limits b/limits"[..]];
        assert_eq!(limits.edits, [(4, 1, 1), (9, 0, 2)]);
        // The edits keep every space. The lines that name the file and its
        // two versions are no part of them.
        let text = "-wait: 1\n+wait:  2\n+x\n+y\n\\ No newline at end of file\n";
        assert_eq!(String::from_utf8_lossy(&limits.text), text);
        // A file whose lines aren't printed is known by its two versions, and
        // a new mode by its number.
        let logo = &read[&b"diff --git a/logo b/logo"[..]];
        let named = "index 3..4 100644\nBinary files a/logo and b/logo differ\n";
        assert_eq!(String::from_utf8_lossy(&logo.text), named);
        assert!(logo.edits.is_empty());
        let run = &read[&b"diff --git a/run b/run"[..]];
        assert_eq!(
            String::from_utf8_lossy(&run.text),
            "old mode 100644\nnew mode 100755\n"
        );

        use Place::*;
        let ours = [(4, 1, 1)];
        // Two lines added above and one changed there move the edit by two.
        assert_eq!(aligned(&ours, &[(6, 1, 1)], &[(0, 0, 2), (2, 1, 1)]), Same);
        assert_eq!(aligned(&ours, &[(4, 1, 1)], &[(0, 0, 2)]), Elsewhere);
        // Changes below it don't move it.
        assert_eq!(aligned(&ours, &[(4, 1, 1)], &[(4, 0, 3), (9, 2, 0)]), Same);
        // A change to the same line leaves no place to compare.
        assert_eq!(aligned(&ours, &[(4, 1, 1)], &[(4, 1, 1)]), Unknown);
        assert_eq!(aligned(&ours, &[(4, 1, 1)], &[(3, 2, 0)]), Unknown);
        // Added lines follow a line.
        let added = [(4, 0, 2)];
        assert_eq!(aligned(&added, &[(3, 0, 2)], &[(4, 1, 0)]), Same);
        assert_eq!(aligned(&added, &[(5, 0, 2)], &[(2, 0, 1)]), Same);
        // Where the other side added a line at the same point, they can come
        // before or after that line, and nowhere else.
        for (at, place) in [(3, Elsewhere), (4, Same), (5, Same), (6, Elsewhere)] {
            assert_eq!(aligned(&added, &[(at, 0, 2)], &[(4, 0, 1)]), place, "{at}");
        }
        // Among several lines the other side added there, nothing says
        // whether they are the same lines.
        for (at, place) in [
            (3, Elsewhere),
            (4, Same),
            (5, Unknown),
            (13, Unknown),
            (14, Same),
            (15, Elsewhere),
        ] {
            let found = aligned(&added, &[(at, 0, 2)], &[(4, 0, 10)]);
            assert_eq!(found, place, "{at}");
        }
        // Lines removed around that point leave no place to compare.
        assert_eq!(aligned(&added, &[(3, 0, 2)], &[(4, 2, 0)]), Unknown);
        // The same place with another size is another edit, and so is one
        // edit where there were two.
        assert_eq!(aligned(&ours, &[(4, 1, 2)], &[]), Elsewhere);
        assert_eq!(
            aligned(&[(4, 1, 1), (9, 1, 1)], &[(4, 1, 1)], &[]),
            Elsewhere
        );
        // One edit at another place settles it, whatever the others are.
        let two = [(4, 1, 1), (9, 1, 1)];
        assert_eq!(
            aligned(&two, &[(4, 1, 1), (8, 1, 1)], &[(4, 1, 1)]),
            Elsewhere
        );
        assert_eq!(
            aligned(&two, &[(4, 1, 1), (9, 1, 1)], &[(4, 1, 1)]),
            Unknown
        );
    }

    #[test]
    fn a_change_is_the_same_only_to_the_letter_and_at_the_same_lines() {
        let patch = |at: u32, text: &str| {
            let patch = format!(
                "diff --git a/limits b/limits\n--- a/limits\n+++ b/limits\n@@ -{at} +{at} @@\n-wait: 1\n+{text}\n"
            );
            places(patch.as_bytes()).unwrap()
        };
        let none = Places::new();
        let ours = patch(4, "wait: 2");
        assert_eq!(placed(&ours, &patch(4, "wait: 2"), &none), Place::Same);
        // A space more is another edit, though Git gives both one name.
        assert_eq!(
            placed(&ours, &patch(4, "wait:  2"), &none),
            Place::Elsewhere
        );
        assert_eq!(placed(&ours, &patch(7, "wait: 2"), &none), Place::Elsewhere);
        // The other side moved the line down by three first.
        let moved = places(b"diff --git a/limits b/limits\n@@ -1,0 +2,3 @@\n+a\n+b\n+c\n").unwrap();
        assert_eq!(placed(&ours, &patch(7, "wait: 2"), &moved), Place::Same);
        // It changed that very line first.
        let rewritten = patch(4, "wait: 9");
        assert_eq!(
            placed(&ours, &patch(4, "wait: 2"), &rewritten),
            Place::Unknown
        );
        // A change to a second file is no part of ours.
        let mut wider = patch(4, "wait: 2");
        wider.insert(b"diff --git a/other b/other".to_vec(), Change::default());
        assert_eq!(placed(&ours, &wider, &none), Place::Elsewhere);
    }
}
