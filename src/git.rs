//! Only operate on worktrees Git registers in both directions.
use crate::disk::{self, Identity};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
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
/// A project's branches, here and on its remote, one to a line: the full
/// name, the commit it names now and, for a name that stands for another
/// branch, that branch.
pub fn tips(repo: &Path) -> Result<String> {
    let format = "--format=%(refname) %(objectname) %(symref)";
    let places = ["refs/heads", "refs/remotes/origin"];
    run(repo, &["for-each-ref", format, places[0], places[1]])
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
    /// The base branch's full name and the commit it named when this was
    /// read. Everything above compares with that commit.
    #[serde(skip)]
    pub tip: (String, String),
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
    /// No branch on a remote does, so this computer has the only copy.
    Here,
}
impl History {
    pub const LISTED: usize = 50;
    /// How long the search for the same changes on the base may take.
    const PATIENCE: Duration = Duration::from_secs(5);
    /// The most file names, in bytes, that the search is narrowed to.
    const NAMED: usize = 64 * 1024;
    /// Whether the branch this was compared with has moved since. `tips` is
    /// what [`tips`] prints for the repository now.
    pub fn moved(&self, tips: &str) -> bool {
        let (name, commit) = &self.tip;
        let now = tips.lines().find_map(|line| {
            let mut parts = line.splitn(3, ' ');
            (parts.next() == Some(name)).then(|| parts.next().unwrap_or(""))
        });
        now != Some(commit)
    }
    /// The worktree has commits that Botmop didn't find on the base.
    pub fn unmerged(&self) -> bool {
        self.ahead > 0 && self.landed == Some(Landed::Missing)
    }
    /// Where else those commits are, in a sentence.
    pub fn elsewhere(&self) -> Option<String> {
        let them = if self.ahead == 1 { "it" } else { "them" };
        Some(match self.held.as_ref().filter(|_| self.unmerged())? {
            Held::Remote(name) => format!("{name} has {them} as of your last fetch."),
            Held::Here => format!("Only this computer has {them}."),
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
        let listed = tips(&self.repo)?;
        // Each branch with the commit it names now. Everything below compares
        // with that commit, so a branch that moves meanwhile changes nothing.
        let mut known = BTreeMap::new();
        let mut names = vec![];
        for line in listed.lines() {
            let mut parts = line.splitn(3, ' ');
            let (name, commit) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let target = parts.next().unwrap_or("");
            if name == "refs/remotes/origin/HEAD" {
                names.extend(target.strip_prefix("refs/remotes/origin/"));
            } else {
                known.insert(name, commit);
            }
        }
        names.extend(["main", "master"]);
        let checked_out = run(&self.repo, &["symbolic-ref", "--short", "-q", "HEAD"]);
        names.extend(checked_out.as_deref().map(str::trim));
        let own = self.branch.as_ref().map(|b| format!("refs/heads/{b}"));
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
            Some(Landed::Missing) => self.held(),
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
            tip: (base.clone(), tip.to_owned()),
        }))
    }
    /// Look for a branch on a remote that holds every commit here.
    fn held(&self) -> Option<Held> {
        let mut refs = command(&self.repo);
        refs.args(["for-each-ref", "--format=%(refname) %(symref)"])
            .arg(format!("--contains={}", self.head))
            .arg("refs/remotes");
        let listed = within(refs, Instant::now() + History::PATIENCE).ok()?;
        let listed = String::from_utf8_lossy(&listed);
        // A remote's `HEAD` is another name for one of its branches, and the
        // only name here that points at a name. A branch can end in `/HEAD`.
        let branch = listed
            .lines()
            .filter_map(|line| line.strip_suffix(' '))
            .find_map(|name| name.strip_prefix("refs/remotes/"));
        Some(branch.map_or(Held::Here, |name| Held::Remote(crate::safe(name))))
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
        // After a rebase or a cherry-pick each commit has a twin on the base.
        let twins = ["rev-list", "--count", "--right-only", "--cherry-pick"];
        let mut alone = git(&twins);
        alone.args([&ours, "--"]);
        if within(alone, until)?.trim_ascii() == b"0" {
            return Ok(Some(Landed::Merged));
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
        // The base's commits that make the worktree's whole change, compared
        // with this many unchanged lines around each edit. Nothing when the
        // change isn't a patch to compare.
        let same = |around: &str| -> Result<Option<Vec<String>>> {
            let mut whole = git(&["diff"]);
            whole.args(plain).arg(around).args([&ours, "--"]);
            // One change has one name.
            let mut ids = self.patch_ids(whole, until)?;
            let (Some((whole, _)), true) = (ids.pop(), ids.is_empty()) else {
                return Ok(None);
            };
            let mut theirs = git(&["log", "-p", "--no-merges"]);
            theirs
                .args(["--no-show-signature", "--format=%H"])
                .args(plain)
                .arg(around)
                .arg(format!("{}..{base}", self.head))
                .arg("--")
                .args(&paths);
            let theirs = self.patch_ids(theirs, until)?.into_iter();
            let found = theirs
                .filter(|(id, _)| *id == whole)
                .map(|(_, commit)| commit);
            Ok(Some(found.collect()))
        };
        // The lines around an edit say where it is, so two commits that make
        // the same edit in two places differ.
        let Some(exact) = same("--unified=3")? else {
            return Ok(None);
        };
        if !exact.is_empty() {
            return Ok(Some(Landed::Merged));
        }
        // The base can change those lines before it takes the squash. The
        // edits are then the same and the lines around them aren't.
        let Some(found) = same("--unified=0")? else {
            return Ok(None);
        };
        if found.is_empty() {
            return Ok(Some(Landed::Missing));
        }
        // Without the lines around it an edit could be another one that looks
        // the same, such as the same number raised in a second place. The
        // title says which it is: a squash takes it from the commit it
        // replaces. Every candidate is read, however many, in the time left.
        for some in found.chunks(64) {
            let mut titles = git(&["log", "--no-walk", "--no-show-signature", "--format=%s"]);
            titles.args(some).arg("--");
            let titles = within(titles, until)?;
            let titles = String::from_utf8_lossy(&titles);
            let merged = titles.lines().map(crate::safe).any(|theirs| {
                own.iter()
                    .any(|ours| !ours.subject.is_empty() && retitled(&ours.subject, &theirs))
            });
            if merged {
                return Ok(Some(Landed::Merged));
            }
        }
        // Under another title, where the edit is says which it is. A squash
        // edits the very lines the worktree does: the same line numbers, once
        // the lines the base added and removed above them are counted.
        let fork = within(git(&["merge-base", base, &self.head]), until)?;
        let fork = String::from_utf8_lossy(&fork);
        let fork = fork.lines().next().context("no commit in common")?;
        let places = |from: &str, to: &str| -> Result<Option<Places>> {
            let mut patch = git(&["diff"]);
            patch.args(plain).args(["--unified=0", from, to, "--"]);
            patch.args(&paths);
            Ok(places(&within(patch, until)?))
        };
        let Some(ours) = places(fork, &self.head)? else {
            return Ok(Some(Landed::Missing));
        };
        for commit in &found {
            let before = format!("{commit}^");
            // A commit that can't be read this way, such as a project's
            // first one, is no match. Running out of time is no answer.
            let read = places(fork, &before).and_then(|between| {
                let theirs = places(&before, commit)?;
                Ok(between.zip(theirs))
            });
            let Ok(read) = read else {
                ensure!(Instant::now() < until, "Git took too long");
                continue;
            };
            let same_lines = read.is_some_and(|(between, theirs)| {
                ours.len() == theirs.len()
                    && ours.iter().all(|(file, edits)| {
                        let moved = between.get(file).map_or(&[][..], Vec::as_slice);
                        theirs
                            .get(file)
                            .is_some_and(|theirs| aligned(edits, theirs, moved))
                    })
            });
            if same_lines {
                return Ok(Some(Landed::Merged));
            }
        }
        Ok(Some(Landed::Missing))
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
/// The edits a patch makes to each file, under the line that names the file.
type Places = BTreeMap<Vec<u8>, Vec<Edit>>;
/// Read where a patch printed without context changes each file. Nothing
/// when a change has no lines to place, as for a binary file or a new mode.
fn places(patch: &[u8]) -> Option<Places> {
    let mut files = Places::new();
    let mut file = None;
    for line in patch.split(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            files.insert(line.to_vec(), vec![]);
            file = Some(line);
        } else if let Some(edit) = line.strip_prefix(b"@@ -") {
            // `@@ -12,3 +14,2 @@`, where a count of one is left out.
            let edit = std::str::from_utf8(edit).ok()?;
            let (old, rest) = edit.split_once(" +")?;
            let (new, _) = rest.split_once(" @@")?;
            let span = |range: &str| -> Option<(u64, u64)> {
                let (at, count) = range.split_once(',').unwrap_or((range, "1"));
                Some((at.parse().ok()?, count.parse().ok()?))
            };
            let ((at, removed), (_, added)) = (span(old)?, span(new)?);
            files.get_mut(file?)?.push((at, removed, added));
        }
    }
    files
        .values()
        .all(|edits| !edits.is_empty())
        .then_some(files)
}
/// Whether `theirs` edits the lines of one file that `ours` edits. The two
/// start from different versions of the file, and `moved` is what changed
/// from ours to theirs: its edits above a line shift that line. An edit of
/// `moved` that touches the same lines leaves no place to compare.
fn aligned(ours: &[Edit], theirs: &[Edit], moved: &[Edit]) -> bool {
    let place = |&(at, removed, _): &Edit| -> Option<i64> {
        // The lines the edit removes, or the two lines it adds between.
        let last = at + removed.saturating_sub(1);
        let mut shift = 0;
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
            } else {
                return None;
            };
            if above {
                shift += came as i64 - gone as i64;
            }
        }
        Some(at as i64 + shift)
    };
    ours.len() == theirs.len()
        && ours.iter().zip(theirs).all(|(mine, other)| {
            (mine.1, mine.2) == (other.1, other.2) && place(mine) == Some(other.0 as i64)
        })
}
/// Whether a commit on the base carries the title of one of the worktree's
/// commits: the same words, or those words and the pull request's number that
/// GitHub adds to a squash, as in `Fix the login (#12)`.
fn retitled(ours: &str, theirs: &str) -> bool {
    let number = |rest: &str| {
        rest.strip_prefix(" (#")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    theirs
        .strip_prefix(ours)
        .is_some_and(|rest| rest.is_empty() || number(rest))
}
/// Run Git and return what it printed. Git is stopped at `until`, so a search
/// through a long history can't hold up what waits for it.
fn within(mut c: Command, until: Instant) -> Result<Vec<u8>> {
    let mut child = c
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("could not start Git")?;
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
        let patch =
            b"diff --git a/limits b/limits\nindex 1..2 100644\n--- a/limits\n+++ b/limits\n\
            @@ -4 +4 @@\n-wait: 1\n+wait: 2\n@@ -9,0 +10,2 @@ tail\n+x\n+y\n";
        let read = places(patch).unwrap();
        let edits = &read[&b"diff --git a/limits b/limits"[..]];
        assert_eq!(edits, &[(4, 1, 1), (9, 0, 2)]);
        // A file whose change has no lines can't be placed.
        assert!(places(b"diff --git a/logo b/logo\nBinary files differ\n").is_none());

        let ours = [(4, 1, 1)];
        // Two lines added above and one changed there move the edit by two.
        assert!(aligned(&ours, &[(6, 1, 1)], &[(0, 0, 2), (2, 1, 1)]));
        assert!(!aligned(&ours, &[(4, 1, 1)], &[(0, 0, 2)]));
        // Changes below it don't move it.
        assert!(aligned(&ours, &[(4, 1, 1)], &[(4, 0, 3), (9, 2, 0)]));
        // A change to the same line leaves no place to compare.
        assert!(!aligned(&ours, &[(4, 1, 1)], &[(4, 1, 1)]));
        assert!(!aligned(&ours, &[(4, 1, 1)], &[(3, 2, 0)]));
        // Added lines follow a line. Lines added at the same point leave no
        // order to compare.
        let added = [(4, 0, 2)];
        assert!(aligned(&added, &[(3, 0, 2)], &[(4, 1, 0)]));
        assert!(aligned(&added, &[(5, 0, 2)], &[(2, 0, 1)]));
        assert!(!aligned(&added, &[(4, 0, 2)], &[(4, 0, 1)]));
        // The same place with another size is another edit.
        assert!(!aligned(&ours, &[(4, 1, 2)], &[]));
    }
}
