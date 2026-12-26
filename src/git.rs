//! Only operate on worktrees Git registers in both directions.
use crate::disk::{self, Identity, Manifest, Reading};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock, mpsc},
    time::{Duration, Instant},
};

fn command(dir: &Path) -> Command {
    let mut c = Command::new("git");
    for (k, _) in env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            c.env_remove(k);
        }
    }
    crate::signals::apart(&mut c)
        .current_dir(dir)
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
            // A project can have Git compare less of what it noted about each
            // file. An edit that keeps the size and time then looks like none.
            "-c",
            "core.checkStat=default",
            "-c",
            "core.trustctime=true",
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
/// Why a folder that holds another repository stays.
pub const NESTED: &str = "nested_repository";
/// Whether this entry is where a repository starts: one named `.git`, or the
/// `HEAD` of a bare repository, which has no `.git` around it. Git itself goes
/// by `HEAD`, `objects` and `refs` side by side.
pub(crate) fn repository(entry: &Path) -> bool {
    let beside = |name| entry.with_file_name(name).is_dir();
    entry.ends_with(".git") || (entry.ends_with("HEAD") && beside("objects") && beside("refs"))
}
/// Only read the effective excludes path for this checkout. A local or
/// worktree setting takes precedence over the user's personal list.
fn excludes_file(dir: &Path) -> Result<OsString> {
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
    let answer = crate::signals::apart(&mut c)
        .current_dir(dir)
        .stdin(Stdio::null())
        .args(["config", "--includes", "--type=path", "--get"])
        .arg("core.excludesFile")
        .output()?;
    Ok(match answer {
        r if r.status.success() => {
            OsStr::from_bytes(r.stdout.strip_suffix(b"\n").unwrap_or(&r.stdout)).into()
        }
        // Git uses this file when the setting is missing.
        r if r.status.code() == Some(1) => env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(env::home_dir()?.join(".config")))
            .map_or("/dev/null".into(), |p| p.join("git/ignore").into()),
        _ => anyhow::bail!("cannot read Git ignore settings"),
    })
}
/// Snapshot the refs once. An unfetched origin still rules out local main.
pub fn tips(repo: &Path) -> Result<String> {
    tips_by(repo, None)
}
fn tips_by(repo: &Path, until: Option<Instant>) -> Result<String> {
    let run = |repo: &Path, args: &[&str]| run_by(repo, args, until);
    let format = "--format=%(refname) %(objectname) %(symref)";
    let mut listed = run(
        repo,
        &["for-each-ref", format, "refs/heads", "refs/remotes"],
    )?;
    // for-each-ref silently omits a dangling symbolic ref.
    match run(repo, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]) {
        Ok(target) => ensure!(
            origin_head(&listed)
                .is_some_and(|name| target.trim() == format!("refs/remotes/origin/{name}")),
            "Missing or changed origin default branch"
        ),
        // Git had no time to answer, so there may well be one.
        Err(e) if until.is_some_and(|until| until <= Instant::now()) => return Err(e),
        // Most projects without an origin have none.
        Err(_) => {}
    }
    if !listed
        .lines()
        .any(|l| l.starts_with("refs/remotes/origin/"))
        && run(repo, &["remote"])?.lines().any(|r| r == "origin")
    {
        listed.push_str("origin unfetched\n");
    }
    Ok(listed)
}
fn branches(listed: &str) -> BTreeMap<&str, &str> {
    listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            Some((fields.next()?, fields.next()?))
        })
        .collect()
}
/// The branch that work is merged into, whether that is the one on origin, and
/// where it is.
fn target(listed: &str) -> Option<(&str, bool, &str)> {
    let tips = branches(listed);
    let remote = origin_head(listed);
    if tips.contains_key("origin")
        || (remote.is_none() && tips.contains_key("refs/remotes/origin/HEAD"))
    {
        return None;
    }
    let has_origin = tips.keys().any(|r| r.starts_with("refs/remotes/origin/"));
    let prefix = if has_origin {
        "refs/remotes/origin/"
    } else {
        "refs/heads/"
    };
    let choices = remote.map_or(&["main", "master"][..], |_| remote.as_slice());
    choices.iter().find_map(|&name| {
        let tip = tips.get(format!("{prefix}{name}").as_str())?;
        Some((name, has_origin, *tip))
    })
}
/// The name of that branch in a project.
pub fn main_branch(repo: &Path) -> Result<String> {
    let listed = tips(repo)?;
    Ok(target(&listed).context("no_main_branch")?.0.into())
}
fn origin_head(listed: &str) -> Option<&str> {
    listed.lines().find_map(|line| {
        line.strip_prefix("refs/remotes/origin/HEAD ")?
            .split_once(' ')?
            .1
            .strip_prefix("refs/remotes/origin/")
    })
}
pub(crate) fn run(dir: &Path, args: &[&str]) -> Result<String> {
    finish(command(dir), dir, args)
}
/// The same, only until then when there is a limit.
fn run_by(dir: &Path, args: &[&str], until: Option<Instant>) -> Result<String> {
    let mut c = command(dir);
    c.arg("--literal-pathspecs").args(args);
    let printed = printed_by(c, until);
    let printed =
        printed.with_context(|| format!("git {} failed in {}", args[0], dir.display()))?;
    Ok(String::from_utf8(printed)?)
}
fn printed_by(mut c: Command, until: Option<Instant>) -> Result<Vec<u8>> {
    let Some(until) = until else {
        let r = c.output().context("could not start Git")?;
        ensure!(r.status.success(), "git failed");
        return Ok(r.stdout);
    };
    within(c, until)
}
/// Match the user's Git status for interactive checkout removal. Folder
/// cleanup and scheduled removal still require the project's own rules.
pub(crate) fn with_ignores(dir: &Path, checkout: &Path, args: &[&str]) -> Result<String> {
    let mut c = command(dir);
    let mut ignores = OsString::from("core.excludesFile=");
    ignores.push(excludes_file(checkout)?);
    c.arg("-c").arg(ignores);
    finish(c, dir, args)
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
/// checkout only where none of them is set. `git` is Git pointed at it, and
/// `own` knows the ones that Git set there itself.
fn plain_settings(git: Command, dir: &Path, own: impl Fn(&str) -> bool) -> Result<()> {
    let config = finish(git, dir, &["config", "--name-only", "--list", "-z"])?;
    for key in config.split('\0') {
        let k = key.to_ascii_lowercase();
        ensure!(
            own(&k)
                || !k.starts_with("filter.")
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
/// after an edit. This answers with the submodules, each with the commit the
/// checkout names for it. A submodule is a repository of its own that the
/// checkout's Git doesn't answer for.
fn nothing_hidden(git: Command, dir: &Path) -> Result<Vec<(PathBuf, String)>> {
    const HIDDEN: &str = "hidden_index";
    let files = finish(git, dir, &["ls-files", "-v", "--stage", "-z"])?;
    let mut submodules = vec![];
    for line in files.split_terminator('\0') {
        let file = line.strip_prefix("H ").context(HIDDEN)?;
        if let Some(submodule) = file.strip_prefix("160000 ") {
            let (named, path) = submodule.split_once('\t').context(HIDDEN)?;
            let commit = named.strip_suffix(" 0").context(HIDDEN)?;
            submodules.push((path.into(), commit.into()));
        }
    }
    Ok(submodules)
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
///
/// `stores` has every submodule below the folder that is checked out, with the
/// folder Git keeps for it. Each has to be the commit that the checkout around
/// it names, and gets the same checks.
pub fn exact(dir: &Path, commit: &str, stores: &BTreeMap<PathBuf, PathBuf>) -> Result<bool> {
    // Checkouts still to look at, each submodule with the address that the
    // checkout around it gives for it. A submodule can have its own.
    let mut left = vec![(dir.to_owned(), dir.join(".git"), commit.to_owned(), None)];
    let mut seen = 0;
    while let Some((at, store, commit, from)) = left.pop() {
        let Some(below) = unchanged(&at, &store, &commit, from.as_deref())? else {
            return Ok(false);
        };
        seen += usize::from(from.is_some());
        for (path, commit) in below {
            let around = &at;
            let at = around.join(path);
            match stores.get(&at) {
                Some(own) => {
                    // Git stores a submodule under its name.
                    let name = own.strip_prefix(store.join("modules"))?;
                    let name = name.to_str().context("unsupported name")?;
                    let key = format!("submodule.{name}.url");
                    let asked = ["config", "--file", ".gitmodules", "--get", &key];
                    let given = run(around, &asked)?;
                    let from = address(given.trim_end_matches('\n'), from.as_deref());
                    left.push((at, own.clone(), commit, Some(from)));
                }
                // One that was never fetched is an empty folder. Git says
                // nothing about a file that someone puts there.
                None if fs::read_dir(&at)?.next().is_none() => {}
                None => return Ok(false),
            }
        }
    }
    // Git says nothing about a repository in an ordinary folder either, so one
    // that no checkout names as its submodule is somebody's own.
    Ok(seen == stores.keys().filter(|at| at.starts_with(dir)).count())
}
/// The full address of a submodule. A project can give one that starts from
/// where the project itself was fetched, such as `../other.git`.
fn address(given: &str, around: Option<&str>) -> String {
    let (Some(around), true) = (around, given.starts_with("./") || given.starts_with("../")) else {
        return given.into();
    };
    let (mut base, mut rest) = (around.trim_end_matches('/'), given.trim_end_matches('/'));
    loop {
        if let Some(after) = rest.strip_prefix("../") {
            base = base.rsplit_once('/').map_or("", |(above, _)| above);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("./") {
            rest = after;
        } else {
            return format!("{base}/{rest}");
        }
    }
}
/// The same for one checkout and the folder Git keeps for it. This answers
/// with the submodules it names, or with nothing where it was changed. `from`
/// is where a submodule was fetched from.
fn unchanged(
    dir: &Path,
    store: &Path,
    commit: &str,
    from: Option<&str>,
) -> Result<Option<Vec<(PathBuf, String)>>> {
    if !store.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Ok(None);
    }
    let name = |p: &Path| p.to_str().map(str::to_owned).context("unsupported name");
    let (git_dir, tree) = (name(store)?, name(dir)?);
    let git = || {
        let mut c = command(dir);
        c.arg(format!("--git-dir={git_dir}"))
            .arg(format!("--work-tree={tree}"));
        c
    };
    // Git notes each submodule's address in the checkout around it, and in the
    // submodule's own settings where it is checked out. Neither is used here.
    let own = |key: &str| {
        let noted = key
            .strip_prefix("submodule.")
            .and_then(|k| k.rsplit_once('.'));
        noted.is_some_and(|(_, what)| matches!(what, "active" | "url" | "update"))
            || (from.is_some() && key == "core.worktree")
    };
    if plain_settings(git(), dir, own).is_err() {
        return Ok(None);
    }
    let Ok(submodules) = nothing_hidden(git(), dir) else {
        return Ok(None);
    };
    // Git would start another Git in each submodule to look for edits, with
    // the submodule's own settings. Those are checked first, one by one.
    let options = [
        "--porcelain=v2",
        "--branch",
        "-z",
        "--ignore-submodules=dirty",
    ];
    let every = ["--untracked-files=all", "--ignored"];
    let listed = finish(git(), dir, &[&["status"][..], &options, &every].concat())?;
    // A line that starts with `#` describes the checkout. Any other line is a
    // file that differs from the commit.
    let mut head = None;
    for line in listed.split(['\0', '\n']).filter(|line| !line.is_empty()) {
        let Some(note) = line.strip_prefix("# ") else {
            return Ok(None);
        };
        head = note.strip_prefix("branch.oid ").or(head);
    }
    let same = head == Some(commit)
        && match from {
            Some(from) => published(git, dir, store, commit, from)?,
            None => true,
        };
    Ok(same.then_some(submodules))
}
/// Whether a line in Git's log of a branch is a fetch from `origin`, which is
/// also where a fetch goes that names no place when there is no other.
fn from_origin(what: &str) -> bool {
    let command = what.rsplit_once(": ").map_or("", |(command, _)| command);
    let mut words = command.split(' ');
    let fetch = words.next() == Some("fetch");
    fetch
        && words
            .find(|word| !word.starts_with('-'))
            .is_none_or(|place| place == "origin")
}
/// Whether the server a submodule was fetched from has everything that the
/// submodule's repository stores, as of the last fetch. The repository keeps
/// its commits itself, so it can hold the only copy of a commit, a stash or a
/// staged file, also after the files are back as they were.
///
/// Git's own logs say what the server had: the branches and tags of the
/// clone, the branches fetched from it since, and the commit that was asked
/// for by name. Everything stored has to be part of those. The commit in use
/// doesn't count by itself, because the server can have dropped it since.
fn published(
    git: impl Fn() -> Command,
    dir: &Path,
    store: &Path,
    commit: &str,
    from: &str,
) -> Result<bool> {
    let origin = finish(git(), dir, &["config", "--get-all", "remote.origin.url"])?;
    if origin.strip_suffix('\n') != Some(from) {
        return Ok(false);
    }
    // A fetch that names no place goes to the branch's own, so the server has
    // to be the only one the settings name.
    let places = [
        "config",
        "--get-regexp",
        r"^(remote\..*|branch\..*\.remote)$",
    ];
    let places = finish(git(), dir, &places)?;
    let ours = |line: &str| {
        line.starts_with("remote.origin.")
            || (line.starts_with("branch.") && line.ends_with(".remote origin"))
    };
    if !places.lines().all(ours) {
        return Ok(false);
    }
    let read = |name: &str| match store.join(name) {
        path if disk::vacant(&path) => Ok(String::new()),
        path => fs::read_to_string(path),
    };
    // The log starts with the clone, its address and its time. Later commands
    // only add to it.
    let log = read("logs/HEAD")?;
    let first = log.lines().next().and_then(|line| line.split_once('\t'));
    let Some((note, _)) = first.filter(|(_, what)| *what == format!("clone: from {from}")) else {
        return Ok(false);
    };
    let cloned = note.rsplit(' ').nth(1).context("unsupported log")?;
    let cloned: i64 = cloned.parse()?;
    // A clone writes the server's branches and tags to one list. Git adds
    // somebody's own to it when it tidies up, and nobody can tell them apart.
    // The list is newer than the clone then.
    let list = store.join("packed-refs");
    if !disk::vacant(&list) && list.symlink_metadata()?.mtime() > cloned {
        return Ok(false);
    }
    let packed = read("packed-refs")?;
    let names = packed.lines().filter_map(|line| line.split_once(' '));
    let tags = names.filter(|(_, name)| name.starts_with("refs/tags/"));
    let mut known: Vec<&str> = tags.map(|(id, _)| id).collect();
    // A branch the server had is in that list, or in a file of its own once a
    // fetch has moved it. The log of that one says where it was fetched from.
    let format = "--format=%(objectname) %(refname) %(symref)";
    let branches = ["for-each-ref", format, "refs/remotes/origin"];
    let branches = finish(git(), dir, &branches)?;
    for line in branches.lines() {
        let mut words = line.split(' ');
        let (Some(id), Some(name), Some("")) = (words.next(), words.next(), words.next()) else {
            continue;
        };
        if !disk::vacant(&store.join(name)) {
            let log = read(&format!("logs/{name}"))?;
            let mut moves = log.lines().map(|line| line.split_once('\t'));
            if log.is_empty() || !moves.all(|line| line.is_some_and(|(_, what)| from_origin(what)))
            {
                return Ok(false);
            }
        }
        known.push(id);
    }
    // Git notes the address without its ending.
    let address = from.trim_end_matches('/');
    let address = address.strip_suffix(".git").unwrap_or(address);
    let asked = format!("'{commit}' of {address}");
    let fetched = read("FETCH_HEAD")?;
    if fetched.lines().any(|line| line.ends_with(&asked)) {
        known.push(commit);
    }
    // A history can be long, so Botmop doesn't wait for this forever.
    let until = Instant::now() + Duration::from_secs(60);
    let list = |args: &[&str], input: String| -> Result<String> {
        let mut c = git();
        c.args(args);
        Ok(String::from_utf8(fed(c, input.into_bytes(), until)?)?)
    };
    let reach = ["rev-list", "--objects", "--no-object-names", "--stdin"];
    let had = list(&reach, known.iter().map(|id| format!("{id}\n")).collect())?;
    let had: HashSet<&str> = had.lines().collect();
    let every = ["cat-file", "--batch-all-objects", "--unordered"];
    let every = [&every[..], &["--batch-check=%(objectname)"]].concat();
    let stored = list(&every, String::new())?;
    let mut extra: BTreeSet<&str> = stored.lines().filter(|id| !had.contains(id)).collect();
    // An update brings the tags of the commits it fetches, each in a file of
    // its own.
    if !extra.is_empty() {
        let tags = ["for-each-ref", "--format=%(objectname) %(*objectname)"];
        let tags = finish(git(), dir, &[&tags[..], &["refs/tags"]].concat())?;
        for (tag, of) in tags.lines().filter_map(|line| line.split_once(' ')) {
            if had.contains(of) {
                extra.remove(tag);
            }
        }
    }
    Ok(had.contains(commit) && extra.is_empty())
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
/// Where Codex keeps its worktrees when CODEX_HOME names another folder.
pub fn codex_worktrees() -> Option<PathBuf> {
    env::var_os("CODEX_HOME").map(|home| PathBuf::from(home).join("worktrees"))
}
/// Whether a path is inside Codex's own folder, and whether it is inside
/// Claude Code's. The folder can still be empty.
pub fn agent_folder(path: &Path) -> (bool, bool) {
    let inside = |name: &str| path.components().any(|c| c.as_os_str() == name);
    let codex = codex_worktrees().is_some_and(|root| path.starts_with(root));
    (codex || inside(".codex"), inside(".claude"))
}
fn owner(path: &Path, admin: &Path) -> Result<Owner> {
    let (mut codex, mut claude) = agent_folder(path);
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
    records_by(repo, None)
}
fn records_by(repo: &Path, until: Option<Instant>) -> Result<Vec<String>> {
    let raw = run_by(repo, &["worktree", "list", "--porcelain", "-z"], until)?;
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
    let path = |r: &str| field(r, "worktree ").map(PathBuf::from);
    Ok(records(repo)?
        .iter()
        .filter(|r| path(r).is_some_and(|p| test(&p)))
        .filter_map(|r| parse(repo, r).ok())
        .collect())
}
fn field<'a>(record: &'a str, key: &str) -> Option<&'a str> {
    record.split('\0').find_map(|line| line.strip_prefix(key))
}
/// The commit and branch of each worktree of a project, by its path.
pub struct Heads(BTreeMap<PathBuf, (String, Option<String>)>);
impl Heads {
    pub fn read(repo: &Path) -> Result<Self> {
        Self::read_by(repo, None)
    }
    fn read_by(repo: &Path, until: Option<Instant>) -> Result<Self> {
        let read = |record: &String| {
            let head = field(record, "HEAD ")?.to_owned();
            let branch = field(record, "branch refs/heads/").map(str::to_owned);
            Some((field(record, "worktree ")?.into(), (head, branch)))
        };
        let records = records_by(repo, until)?;
        Ok(Self(records.iter().filter_map(read).collect()))
    }
    /// The same worktree on the commit and branch it has here.
    pub fn tree(&self, tree: &Tree) -> Option<Tree> {
        let (head, branch) = self.0.get(&tree.path)?.clone();
        Some(Tree {
            head,
            branch,
            ..tree.clone()
        })
    }
}
/// Where the worktrees and branches of a project were at one time.
pub struct Listing {
    repo: PathBuf,
    heads: Heads,
    tips: String,
}
fn parse(repo: &Path, record: &str) -> Result<Tree> {
    let field = |key: &str| field(record, key);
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
    let repo_id = disk::identity(&common)?.numbers();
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
/// The same text with Unix line endings, when every line of it ends the way
/// Windows ends one.
fn unix_lines(content: &[u8]) -> Option<Vec<u8>> {
    let mut text = Vec::with_capacity(content.len());
    let mut bytes = content.iter().copied();
    while let Some(b) = bytes.next() {
        match b {
            b'\r' if bytes.next()? == b'\n' => text.push(b'\n'),
            b'\r' | b'\n' => return None,
            _ => text.push(b),
        }
    }
    Some(text)
}
impl Tree {
    pub fn id(&self) -> String {
        format!("W{}", crate::id(self.admin.as_os_str().as_encoded_bytes()))
    }
    /// Tells the worktree apart from any other, also after it moved. Another
    /// one at the same path has the same `id`, but not this. Linux can give
    /// the next one the same folder numbers, and then only `same` tells.
    pub fn itself(&self) -> Result<String> {
        Ok(crate::id(&serde_json::to_vec(&(
            self.admin_id.numbers(),
            self.root_id.numbers(),
        ))?))
    }
    /// As versions up to 0.3.20 noted it, for digests that outlast an update.
    pub fn numbered(&self) -> Self {
        Self {
            admin_id: self.admin_id.numbers(),
            root_id: self.root_id.numbers(),
            ..self.clone()
        }
    }
    /// Whether this is the same worktree, also after a commit or on another
    /// branch.
    pub fn same(&self, other: &Self) -> bool {
        let ids = |t: &Self| [&t.repo_id, &t.admin_id, &t.root_id].map(Identity::clone);
        ids(self) == ids(other)
    }
    pub fn refresh(&self) -> Result<Self> {
        lookup(&self.repo, &self.path)
    }
    pub fn check(&self) -> Result<()> {
        self.check_beside(&Manifest::default())
    }
    /// As `check`, but a file or link that `carried` lists isn't a local change.
    /// The project's own ignore rules don't always name them.
    pub fn check_beside(&self, carried: &Manifest) -> Result<()> {
        ensure!(
            !self.locked && disk::vacant(&self.admin.join("locked")),
            "locked"
        );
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
        // The Codex app keeps these while it manages the checkout, and Git
        // leaves the others when a merge or rebase stopped for help. Someone
        // may still come back to either.
        for (p, code) in [
            ("codex-thread.json", "codex_app"),
            ("codex-synced-branch.json", "codex_app"),
            ("AUTO_MERGE", "git_notes"),
            ("MERGE_MSG", "git_notes"),
            ("REBASE_HEAD", "git_notes"),
        ] {
            ensure!(disk::vacant(&self.admin.join(p)), code);
        }
        plain_settings(command(&self.path), &self.path, |_| false)?;
        ensure!(disk::vacant(&self.path.join(".gitmodules")), "submodule");
        let submodules = nothing_hidden(command(&self.path), &self.path)?;
        ensure!(submodules.is_empty(), "hidden_index");
        let status = with_ignores(
            &self.path,
            &self.path,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
        )?;
        let known = |s: &str| {
            let mut files = carried.entries.iter().filter(|e| !e.directory);
            s.strip_prefix("?? ")
                .is_some_and(|rel| files.any(|e| e.relative == Path::new(rel)))
        };
        ensure!(status.split_terminator('\0').all(known), "local_changes");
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
    /// Tracked files at or below any of these places in the worktree.
    pub(crate) fn tracked_at(&self, rels: &[&str]) -> Result<Vec<PathBuf>> {
        let list = run(&self.path, &[&["ls-files", "-z", "--"], rels].concat())?;
        Ok(list.split_terminator('\0').map(PathBuf::from).collect())
    }
    /// Everything here that Git doesn't have, ignored or not. A folder without
    /// a tracked file is one entry.
    pub fn untracked(&self) -> Result<Vec<PathBuf>> {
        let list = run(&self.path, &["ls-files", "--others", "--directory", "-z"])?;
        let names = list.split_terminator('\0');
        let names = names.map(|s| s.trim_end_matches('/').into()).collect();
        Ok(disk::spelled(&self.path, names))
    }
    /// What the project's own rules ignore here. A folder with nothing else
    /// in it is one entry. Personal rules don't count.
    pub fn ignored_files(&self) -> Result<Vec<PathBuf>> {
        let list = run(
            &self.path,
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "--no-empty-directory",
                "-z",
            ],
        )?;
        let names = list.split_terminator('\0');
        let names = names.map(|s| s.trim_end_matches('/').into()).collect();
        Ok(disk::spelled(&self.path, names))
    }
    /// Files that Git keeps with Unix line endings and writes here with Windows
    /// ones, because the project's attributes ask for that. A new checkout has
    /// the same bytes again.
    fn windows_files(&self) -> Result<BTreeSet<PathBuf>> {
        let list = run(&self.path, &["ls-files", "--eol", "-z"])?;
        let windows = |line: &str| {
            let (about, name) = line.split_once('\t')?;
            let has = |part: &str| about.split_whitespace().any(|p| p == part);
            (has("i/lf") && has("w/crlf") && has("eol=crlf")).then(|| name.into())
        };
        Ok(list.split_terminator('\0').filter_map(windows).collect())
    }
    /// The same base for the list, confirmation and final check. A local
    /// branch can include work that hasn't reached the remote yet.
    pub(crate) fn base(&self, listed: &str) -> Option<(String, String)> {
        let (name, has_origin, tip) = target(listed)?;
        if self.branch.as_deref() == Some(name) {
            return None;
        }
        let base = if has_origin {
            format!("origin/{name}")
        } else {
            name.to_owned()
        };
        Some((base, tip.to_owned()))
    }

    /// A clean status alone can hide ignored data, or files whose bytes
    /// differ from the index after Git normalization. `generated` lists the
    /// only extra folders allowed, with their digests. A folder that holds no
    /// file loses nothing, so it can go along.
    pub fn pristine(&self, generated: &BTreeMap<PathBuf, String>) -> Result<String> {
        let none = Manifest::default();
        self.pristine_beside(generated, &none, &none, Reading::Full)
    }
    /// As `pristine`, for a checkout that may also hold what `carried` and
    /// `ignored` list.
    pub fn pristine_beside(
        &self,
        generated: &BTreeMap<PathBuf, String>,
        carried: &Manifest,
        ignored: &Manifest,
        reading: Reading,
    ) -> Result<String> {
        Ok(self
            .files_beside(generated, carried, ignored, reading)?
            .digest)
    }
    /// The same with a record of the names, sizes and dates.
    pub(crate) fn files_beside(
        &self,
        generated: &BTreeMap<PathBuf, String>,
        carried: &Manifest,
        ignored: &Manifest,
        reading: Reading,
    ) -> Result<Manifest> {
        ensure!(self.branch.is_some(), "no_branch");
        self.check_beside(carried)?;
        let expected = run(&self.path, &["ls-tree", "-r", "-z", "HEAD"])?;
        // What Git records of each file: its kind and the ID of its contents.
        let mut files = BTreeMap::new();
        for line in expected.split_terminator('\0') {
            let (meta, name) = line.split_once('\t').context("invalid Git tree")?;
            let rel = Path::new(name);
            let link = meta.starts_with("120000 ");
            ensure!(
                disk::valid_path(rel) && !rel.is_absolute() && (link || meta.starts_with("100")),
                "non_regular_tracked_file"
            );
            let id = meta.rsplit(' ').next().context("invalid Git tree")?;
            files.insert(rel, (link, id));
        }
        let spared = || [carried, ignored].into_iter().flat_map(|m| &m.entries);
        // Only files and links are left out. A folder in either list may hold
        // something else, so the walk looks inside it.
        let spare: BTreeSet<&Path> = spared()
            .filter(|e| !e.directory)
            .map(|e| e.relative.as_path())
            .collect();
        let walked = disk::checkout(
            &self.path,
            &|rel| generated.contains_key(rel) || spare.contains(rel),
            &|rel| files.get(rel).is_some_and(|(link, _)| *link),
        )?;
        let mut seen = 0;
        for e in walked.entries.iter().filter(|e| !e.directory) {
            let Some((link, id)) = files.get(e.relative.as_path()) else {
                anyhow::bail!("extra_files")
            };
            ensure!(*link == e.link.is_some(), CHANGED);
            if let Some(target) = &e.link {
                // Git records the path that a link says it points to.
                let mut own = Blob::new(target.as_os_str().len() as u64);
                own.add(target.as_os_str().as_bytes());
                ensure!(own.id() == *id, CHANGED);
            }
            seen += 1;
        }
        ensure!(seen == files.len(), "missing_files");
        // A file with attributes that goes with the worktree. A new checkout
        // wouldn't have what it asks for.
        let gone = |rel: &Path| {
            let mut around = spared().filter(|e| e.relative.ends_with(".gitattributes"));
            around.any(|e| e.relative.parent().is_some_and(|dir| rel.starts_with(dir)))
        };
        let windows = OnceLock::new();
        // One pass over each file compares it with Git and records it.
        let manifest = walked.read(&|rel, file, m| {
            ensure!(m.len() <= LARGE, "large_file");
            let id = files.get(rel).map_or("", |(_, id)| id);
            let (mut own, mut hash) = (Blob::new(m.len()), blake3::Hasher::new());
            disk::read_through(file, m, &mut |part| {
                own.add(part);
                hash.update(part);
            })?;
            let digest = hash.finalize();
            if own.id() != id {
                let content = disk::read(&self.path.join(rel), LARGE)?;
                let text = unix_lines(&content).filter(|_| blake3::hash(&content) == digest);
                let same = text.is_some_and(|text| {
                    let mut own = Blob::new(text.len() as u64);
                    own.add(&text);
                    own.id() == id
                });
                ensure!(same && !gone(rel), CHANGED);
                let written = windows.get_or_init(|| self.windows_files().ok());
                let written = written.as_ref().is_some_and(|files| files.contains(rel));
                ensure!(written, CHANGED);
            }
            Ok(digest.to_hex().to_string())
        })?;
        for (rel, digest) in generated.iter().filter(|_| reading == Reading::Full) {
            ensure!(
                disk::manifest(&self.path.join(rel))?.matches(digest),
                "generated_files_changed"
            );
        }
        Ok(manifest)
    }
}
const CHANGED: &str = "tracked_content_changed";
/// The ID that Git gives a file's contents.
struct Blob(sha1::Sha1);
impl Blob {
    fn new(size: u64) -> Self {
        use sha1::Digest;
        Self(sha1::Sha1::new_with_prefix(format!("blob {size}\0")))
    }
    fn add(&mut self, part: &[u8]) {
        sha1::Digest::update(&mut self.0, part)
    }
    fn id(self) -> String {
        crate::hex(&sha1::Digest::finalize(self.0))
    }
}
/// Botmop reads a whole tracked file to compare it, up to this size.
const LARGE: u64 = 128 * 1024 * 1024;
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
    /// Pin the comparison to this commit while the review is open.
    #[serde(skip)]
    pub tip: String,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Unknown history must never count as a successful comparison.
    pub fn integrated(&self) -> bool {
        self.ahead == 0 || matches!(self.landed, Some(Landed::Same | Landed::Merged))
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
            Held::Here(only) if *only < self.ahead => {
                format!("Only this computer has {only} of them.")
            }
            Held::Here(_) => format!("Only this computer has {them}."),
        })
    }
    /// Where the worktree's own commits stand, in a sentence.
    pub fn standing(&self) -> Option<String> {
        let base = crate::safe(&self.base);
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
type Refs = Arc<OnceLock<Option<String>>>;
type Comparison = (usize, usize, Option<Landed>);

/// A single private file for interactive scans. Only the comparison of two
/// immutable commits is reusable. Re-read branch names and remote copies.
pub struct Comparisons {
    refs: Mutex<BTreeMap<PathBuf, Refs>>,
    previous: BTreeMap<String, Comparison>,
    seen: Mutex<BTreeMap<String, Comparison>>,
    /// How long Git may take to list a project's branches, and then to count
    /// and name one worktree's commits.
    patience: Duration,
}
impl Default for Comparisons {
    fn default() -> Self {
        Self {
            refs: Mutex::default(),
            previous: BTreeMap::new(),
            seen: Mutex::default(),
            patience: Self::PATIENCE,
        }
    }
}

impl Comparisons {
    const FILE: &str = "comparisons.json";
    /// Counting takes a few seconds in the largest projects, and longer on a
    /// busy disk. Git that takes longer than this is stuck, such as on a
    /// network drive that is gone.
    pub const PATIENCE: Duration = Duration::from_secs(60);

    /// Give up on Git after another time than usual.
    pub fn patient(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    pub fn load(dir: &Path) -> Self {
        let previous = disk::read(&dir.join(Self::FILE), 1024 * 1024)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            previous,
            ..Default::default()
        }
    }

    /// Save only comparisons seen this run, bounding the cache to one scan.
    pub fn save(&self, dir: &Path) {
        if let Ok(seen) = self.seen.lock()
            && !seen.is_empty()
            && *seen != self.previous
        {
            let _ = crate::journal::store(dir, Self::FILE, &*seen);
        }
    }

    /// List a project's worktrees and branches as they are now. `renew` makes
    /// the next answers go by it.
    ///
    /// The worktrees come first. A commit that is made between the two
    /// listings is then on its branch in the second one, and the branch
    /// decides.
    pub fn list(&self, repo: &Path) -> Result<Listing> {
        let until = Some(Instant::now() + self.patience);
        Ok(Listing {
            repo: repo.into(),
            heads: Heads::read_by(repo, until)?,
            tips: tips_by(repo, until)?,
        })
    }
    /// Go by this listing from now on.
    pub fn renew(&self, new: Listing) -> Result<Heads> {
        self.refs
            .lock()
            .map_err(|_| anyhow::anyhow!("Git scan interrupted"))?
            .insert(new.repo, Arc::new(OnceLock::from(Some(new.tips))));
        Ok(new.heads)
    }

    pub fn history(&self, tree: &Tree) -> Result<Option<History>> {
        // Resolve a repository once per scan, outside the map lock so
        // unrelated repositories can still be read in parallel.
        let refs = self
            .refs
            .lock()
            .map_err(|_| anyhow::anyhow!("Git scan interrupted"))?
            .entry(tree.repo.clone())
            .or_default()
            .clone();
        let listed = refs
            .get_or_init(|| tips_by(&tree.repo, Some(Instant::now() + self.patience)).ok())
            .as_deref()
            .context("Cannot read Git branches")?;
        tree.compare(listed, Some(self))
    }
}

impl Tree {
    /// Git runs in the main checkout and never in the worktree, where a
    /// running program would make the worktree look in use.
    pub fn history(&self) -> Result<Option<History>> {
        self.history_from(&tips(&self.repo)?)
    }
    pub fn history_from(&self, listed: &str) -> Result<Option<History>> {
        self.compare(listed, None)
    }
    fn compare(&self, listed: &str, cache: Option<&Comparisons>) -> Result<Option<History>> {
        // Each branch with the commit it names now. Everything below compares
        // with that commit, so a branch that moves meanwhile changes nothing.
        let known = branches(listed);
        let own = self.branch.as_ref().map(|b| format!("refs/heads/{b}"));
        // The worktree's own branch may have a commit that was made after
        // the worktree was listed. Its commits are the branch's as it is now.
        let now = own.as_deref().and_then(|own| known.get(own));
        if let Some(&tip) = now.filter(|tip| **tip != self.head && !tip.is_empty()) {
            let moved = Self {
                head: tip.into(),
                ..self.clone()
            };
            return moved.compare(listed, cache);
        }
        let Some((base, tip)) = self.base(listed) else {
            return Ok(None);
        };
        let cached = cache
            .filter(|_| {
                disk::vacant(&self.repo.join(".git/shallow"))
                    && disk::vacant(&self.repo.join(".git/info/grafts"))
            })
            .map(|cache| {
                let key = format!(
                    "{}:{}:{}:{}:{}",
                    env!("CARGO_PKG_VERSION"),
                    self.repo_id.dev,
                    self.repo_id.ino,
                    self.head,
                    tip
                );
                (cache, blake3::hash(key.as_bytes()).to_hex().to_string())
            });
        // A final check has no limit, so a slow disk never decides whether a
        // worktree can go.
        let until = cache.map(|cache| Instant::now() + cache.patience);
        let known = cached.as_ref().and_then(|(cache, key)| {
            let seen = cache.seen.lock().ok()?.get(key).copied();
            seen.or_else(|| cache.previous.get(key).copied())
        });
        let (ahead, behind, landed) = match known {
            Some(answer) => answer,
            None => self.compare_commits(&tip, until)?,
        };
        if let Some((cache, key)) = cached
            && (ahead == 0 || landed.is_some())
            && let Ok(mut seen) = cache.seen.lock()
        {
            seen.insert(key, (ahead, behind, landed));
        }
        let commits = if ahead == 0 {
            vec![]
        } else {
            self.commits(&tip, until)?
        };
        let held = match landed {
            Some(Landed::Missing) => self.held(&tip, listed),
            _ => None,
        };
        let remote = base.starts_with("origin/");
        Ok(Some(History {
            base,
            tip,
            ahead,
            behind,
            commits,
            remote,
            landed,
            held,
        }))
    }
    fn compare_commits(&self, tip: &str, until: Option<Instant>) -> Result<Comparison> {
        let range = format!("{tip}...{}", self.head);
        let count = ["rev-list", "--left-right", "--count", &range, "--"];
        let counts = run_by(&self.repo, &count, until)?;
        let (behind, ahead) = counts
            .trim()
            .split_once('\t')
            .context("unexpected commit count")?;
        let (behind, ahead) = (behind.parse()?, ahead.parse()?);
        let landed = if ahead == 0 {
            None
        } else {
            self.landed(tip, behind, ahead).unwrap_or(None)
        };
        Ok((ahead, behind, landed))
    }

    fn commits(&self, tip: &str, until: Option<Instant>) -> Result<Vec<Commit>> {
        // A project's own settings could make Git start a signature checker.
        let mut log = command(&self.repo);
        log.args(["--literal-pathspecs", "log", "-z", "--no-show-signature"])
            .arg(format!("--max-count={}", History::LISTED))
            .arg("--format=%h%x1f%ct%x1f%s")
            .arg(format!("{tip}..{}", self.head))
            .arg("--");
        let log = printed_by(log, until).context("git log failed")?;
        let log = String::from_utf8_lossy(&log);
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
        Ok(commits)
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
        let named = known.iter().filter_map(|line| {
            let mut words = line.strip_prefix("refs/remotes/")?.split(' ');
            Some((words.next()?, words.next()?, words.next()?))
        });
        let mut named: Vec<_> = named.collect();
        let others = named.iter().map(|(_, commit, _)| format!("^{commit}\n"));
        let others: String = others.collect();
        let only = fed(only, others.into_bytes(), until).ok()?;
        let only: usize = String::from_utf8_lossy(&only).trim().parse().ok()?;
        if only > 0 {
            return Some(Held::Here(only));
        }
        // The listed branches hold every commit, so one of them holds the
        // newest. A fetch removed or moved it since. Its listed commit still
        // tells which one it was.
        named.retain(|(_, _, other)| other.is_empty());
        named.sort_by_key(|(_, commit, _)| *commit != self.head);
        let holds = |commit: &str| {
            let mut c = command(&self.repo);
            c.args(["merge-base", "--is-ancestor", &self.head, commit]);
            commit == self.head || within(c, until).is_ok()
        };
        let (name, ..) = named.iter().find(|(_, commit, _)| holds(commit))?;
        Some(Held::Remote(crate::safe(name)))
    }
    /// Where this worktree's own commits stand on `base`. Like `history`,
    /// this only reads and stays out of the worktree. Nothing when it can't
    /// tell in the time it has.
    fn landed(&self, base: &str, behind: usize, ahead: usize) -> Result<Option<Landed>> {
        let until = Instant::now() + History::PATIENCE;
        let git = |args: &[&str]| {
            let mut c = command(&self.repo);
            c.arg("--literal-pathspecs").args(args);
            c
        };
        // A three-dot diff needs one unambiguous common starting point.
        let forks = within(git(&["merge-base", "--all", base, &self.head]), until)?;
        let forks = String::from_utf8_lossy(&forks);
        let mut forks = forks.lines();
        let fork = forks.next().context("no commit in common")?;
        if forks.next().is_some() {
            return Ok(None);
        }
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
        let mut unplaced = false;
        if ahead > 1 {
            match self.twins(&ours, &plain, until)? {
                Some(true) => return Ok(Some(Landed::Merged)),
                Some(false) => {}
                // An ambiguous individual edit doesn't rule out a clear
                // squash of the complete change.
                None => unplaced = true,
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
            return Ok((!unplaced).then_some(Landed::Missing));
        }
        // Such a name fits every commit that makes edits which look the same
        // anywhere in those files, such as the same number raised in a second
        // place. The squash makes the worktree's own edits: the same text to
        // the letter, at the same lines once the lines the base added and
        // removed above them are counted.
        let places = |from: &str, to: &str| self.patch(&plain, from, to, &paths, until);
        let ours = places(fork, &self.head)?;
        // Whether a commit makes the same edits where nothing says at which
        // lines: the base moved or rewrote those very lines first.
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
        // Stop the first program when the second one gave up. As in `answer`,
        // nobody waits for it then.
        let ids = match ids {
            Ok(ids) => ids,
            Err(e) => {
                let _ = patch.kill();
                std::thread::spawn(move || patch.wait());
                return Err(e);
            }
        };
        let printed = patch.wait()?.success();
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
    let Ok(printed) = printed else {
        let _ = child.kill();
        // A program that waits for a disk can't end before that answers, so
        // nobody waits for it here.
        std::thread::spawn(move || child.wait());
        anyhow::bail!("Git took too long");
    };
    let ended = child.wait()?;
    let printed = printed?;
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
    fn a_submodule_address_can_start_from_the_project_around_it() {
        let around = Some("https://example.invalid/team/app.git");
        for (given, full) in [
            ("../lib.git", "https://example.invalid/team/lib.git"),
            ("../../other/lib/", "https://example.invalid/other/lib"),
            ("./lib.git", "https://example.invalid/team/app.git/lib.git"),
            ("https://example.invalid/lib", "https://example.invalid/lib"),
        ] {
            assert_eq!(address(given, around), full);
        }
        assert_eq!(address("../lib.git", None), "../lib.git");
    }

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
